// The service worker (public/sw.js) run against fake worker globals: it serves
// and caches only the bytes its build lists (INTEGRITY, SHELL_SHA256), and a
// tapped notification leads only to a path of this origin. Also the build
// step that writes the table (build/service-worker.ts).

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { CANONICAL_HUB as VERIFIER_CANONICAL_HUB } from "../../scripts/verify-web.mjs";
import { cloudConfig } from "../build/cloud-mode.js";
import { CANONICAL_HUB, fillServiceWorker, inlineScriptSources } from "../build/service-worker.js";
import { pickLanguage } from "../src/i18n/match.js";

const ORIGIN = "https://droppen.test";
const SOURCE = readFileSync(new URL("../public/sw.js", import.meta.url), "utf8");
/** The worker's cache (bumped by hand as the kill switch: docs/web-integrity.md). */
const CACHE = /^const CACHE = "([^"]+)";$/m.exec(SOURCE)![1]!;
/** Where a build's cache says an install is still filling it: one still there later died part way. */
const INSTALLING = /^const INSTALLING = "([^"]+)";$/m.exec(SOURCE)![1]!;
/** Where a build's cache notes the caches there were when its install began. */
const BEFORE = /^const BEFORE = "([^"]+)";$/m.exec(SOURCE)![1]!;
/** The request header the worker keeps its own copies under, and their Vary. */
const COPY = /^const COPY = "([^"]+)";$/m.exec(SOURCE)![1]!;
/** Whether `res` is kept as the worker keeps an asset: its content type, and a Vary on COPY alone. */
const ownForm = (res: Response) => [...res.headers.keys()].join() === "content-type,vary" && res.headers.get("vary") === COPY;
const sha = (bytes: string | Uint8Array) => createHash("sha256").update(bytes).digest("hex");

const APP = "console.log('the app')";
const VENDOR = "export const lib = 1;";
const EVIL = "fetch('https://evil.example/' + localStorage.key(0))";
const SHELL = `<!doctype html><html><head><title>Droppen</title></head><body><script type="module" src="/assets/app-1.js"></script></body></html>`;
/** A built shell with an inline boot script, as the real one has. */
const BOOT = "document.documentElement.dataset.boot = '1'";
const BUILT = SHELL.replace("<title>Droppen</title>", `<title>Droppen</title><script>${BOOT}</script>`);
const marked = (origin = "wss://droppen.test") => SHELL.replace("<head>", `<head><meta name="droppen-hub" content="${origin}" />`);
/** The marker as a host that has not been updated yet writes it: still read for one release. */
const legacyMarked = (origin = "wss://droppen.test") => SHELL.replace("<head>", `<head><meta name="rh-hub" content="${origin}" />`);
const JS = { "content-type": "text/javascript; charset=utf-8" };
const HTML = { "content-type": "text/html; charset=utf-8" };

/** One kept response, and the headers of the request it was kept for (what its Vary compares). */
type Entry = { headers: Record<string, string>; res: Response; size: number };

/**
 * How an engine's put treats what is there under the URL: the standard's
 * replaces every copy the request matches (Vary minded) with the new one;
 * WebKit's writes over the first of them in place, leaving the rest;
 * Chromium keeps one copy a URL, whatever its Vary.
 */
type Engine = "standard" | "webkit" | "chromium";

/**
 * One Cache: request URL → its responses, as the browser keeps them. One sent
 * with a Vary answers only a request with the same values of the headers it
 * names (`*`: none), unless asked with `ignoreVary`.
 */
class FakeCache {
  entries = new Map<string, Entry[]>();
  constructor(private readonly storage?: Storage) {}
  private key(req: Request | string) {
    return new URL(typeof req === "string" ? req : req.url, ORIGIN).href;
  }
  private static headers(req: Request | string) {
    return typeof req === "string" ? {} : Object.fromEntries(req.headers);
  }
  private static fits(entry: Entry, req: Request | string, ignoreVary = false) {
    if (ignoreVary) return true;
    const vary = (entry.res.headers.get("vary") ?? "").toLowerCase().split(",").map((v) => v.trim()).filter(Boolean);
    if (vary.includes("*")) return false;
    const asked = FakeCache.headers(req);
    return vary.every((name) => (entry.headers[name] ?? null) === (asked[name] ?? null));
  }
  async match(req: Request | string, opts: { ignoreVary?: boolean } = {}) {
    return this.entries.get(this.key(req))?.find((e) => FakeCache.fits(e, req, opts.ignoreVary))?.res.clone();
  }
  async matchAll(req: Request | string, opts: { ignoreVary?: boolean } = {}) {
    return (this.entries.get(this.key(req)) ?? []).filter((e) => FakeCache.fits(e, req, opts.ignoreVary)).map((e) => e.res.clone());
  }
  /** A put changes what is there all at once (as its engine does), or, with no room for it, nothing. */
  async put(req: Request | string, res: Response) {
    const key = this.key(req);
    const size = (await res.clone().arrayBuffer()).byteLength;
    const before = this.entries.get(key) ?? [];
    const entry = { headers: FakeCache.headers(req), res: res.clone(), size };
    const engine = this.storage?.engine ?? "standard";
    const first = before.findIndex((e) => FakeCache.fits(e, req));
    const after =
      engine === "chromium"
        ? [entry]
        : engine === "webkit" && first >= 0
          ? before.map((e, i) => (i === first ? entry : e))
          : [...before.filter((e) => !FakeCache.fits(e, req)), entry];
    const bytes = (list: Entry[]) => list.reduce((n, e) => n + e.size, 0);
    if (this.storage && (this.storage.full || this.storage.used() - bytes(before) + bytes(after) > this.storage.limit)) {
      throw new DOMException("the origin's storage is full", "QuotaExceededError");
    }
    this.entries.set(key, after);
  }
  async delete(req: Request | string, opts: { ignoreVary?: boolean } = {}) {
    const key = this.key(req);
    this.storage?.onDelete?.(this, new URL(key).pathname);
    const before = this.entries.get(key) ?? [];
    const kept = before.filter((e) => !FakeCache.fits(e, req, opts.ignoreVary));
    if (kept.length === before.length) return false;
    if (kept.length === 0) this.entries.delete(key);
    else this.entries.set(key, kept);
    return true;
  }
  /** The requests its copies were kept for: all of them, or those of `req` (minding their Vary, unless `ignoreVary`). */
  async keys(req?: Request | string, opts: { ignoreVary?: boolean } = {}) {
    return [...this.entries]
      .filter(([url]) => req === undefined || url === this.key(req))
      .flatMap(([url, list]) => list.filter((e) => req === undefined || FakeCache.fits(e, req, opts.ignoreVary)).map((e) => ({ url, e })))
      .map(({ url, e }) => new Request(url, { headers: e.headers }));
  }
  /** Its bodies' bytes, for {@link Storage}'s quota. */
  bytes() {
    let n = 0;
    for (const list of this.entries.values()) for (const e of list) n += e.size;
    return n;
  }
  /** What it keeps under `path`, however it was kept. */
  async text(path: string) {
    return (await this.match(path, { ignoreVary: true }))?.text();
  }
  /** Marked as an install's cache: what an install that died part way leaves, its mark still there. */
  async installing() {
    await this.put(INSTALLING, new Response("{}", { headers: { "content-type": "application/json" } }));
    return this;
  }
  /** Its paths, sorted. */
  async paths() {
    return (await this.keys()).map((r) => new URL(r.url).pathname).sort();
  }
}

/** The browser's Cache Storage for one origin, with a quota every cache it opens shares (bytes of bodies). */
class Storage extends Map<string, FakeCache> {
  /** No room left at all: every put fails, changing nothing. */
  full = false;
  /** Whose puts its caches make. */
  engine: Engine = "standard";
  /** Told of each delete from one of its caches, before it is done. */
  onDelete?: (cache: FakeCache, path: string) => void;
  constructor(public limit = Number.POSITIVE_INFINITY) {
    super();
  }
  used() {
    let bytes = 0;
    for (const cache of this.values()) bytes += cache.bytes();
    return bytes;
  }
}

/** A network answer: its body and headers, and, for a response that is not a plain 200 from its own URL, what else it says. */
type Answer = [string, Record<string, string>] | [string, Record<string, string>, { status?: number; url?: string; redirected?: boolean }] | number;

type Listener = (event: any) => void;

/**
 * Load sw.js with the build's markers filled in (`table`, `shell`) into a fake
 * worker: its `caches`, a `fetch` answering from `network` (path → [body,
 * headers] or a status), `clients` that record what they were asked.
 */
function worker(
  opts: {
    network?: Record<string, Answer>;
    precache?: string[];
    precacheCloud?: string[];
    languages?: Record<string, { prefix: string; files: string[] }>;
    table?: Record<string, string>;
    shell?: string;
    scripts?: string[];
    httpCache?: Record<string, string>;
    hub?: string;
    /** The worker's `navigator`: its `languages` and `language`. */
    navigator?: { languages?: string[]; language?: string };
    /** The build's id, which names its own cache. */
    build?: string;
    /** The browser's Cache Storage, when another worker of this origin shares it. */
    stores?: Map<string, FakeCache>;
    /** The worker's source, when not public/sw.js as it is (the kill switch). */
    source?: string;
    /** Called with each path the worker fetches, before the network answers. */
    onFetch?: (path: string) => void;
    /** What the network's answer to a path waits for, if anything (a response still on its way). */
    hold?: (path: string) => Promise<void> | undefined;
  } = {},
) {
  const source = opts.source ?? SOURCE;
  const table = opts.table ?? { "/assets/app-1.js": sha(APP), "/assets/vendor-1.js": sha(VENDOR) };
  const build = opts.build ?? "test";
  const text = source.replace("const PRECACHE = [];", `const PRECACHE = ${JSON.stringify(opts.precache ?? [])};`)
    .replace("const PRECACHE_CLOUD = [];", `const PRECACHE_CLOUD = ${JSON.stringify(opts.precacheCloud ?? [])};`)
    .replace("const INTEGRITY = {};", `const INTEGRITY = ${JSON.stringify(table)};`)
    .replace('const SHELL_SHA256 = "";', `const SHELL_SHA256 = ${JSON.stringify(opts.shell ?? sha(SHELL))};`)
    .replace("const SHELL_SCRIPTS = [];", `const SHELL_SCRIPTS = ${JSON.stringify(opts.scripts ?? [])};`)
    .replace('const HUB_ORIGIN = "";', `const HUB_ORIGIN = ${JSON.stringify(opts.hub ?? "")};`)
    .replace("const LANGUAGES = {};", `const LANGUAGES = ${JSON.stringify(opts.languages ?? {})};`)
    .replace('const BUILD = "";', `const BUILD = ${JSON.stringify(build)};`);
  assert.notEqual(text, source, "the markers are there to fill in");
  /** This build's own cache, as the worker names it. */
  const generation = /^const CACHE = "([^"]+)";$/m.exec(source)![1]!;
  const own = source.includes('const BUILD = "";') ? `${generation}-${build}` : generation;
  const stores = opts.stores ?? new Storage();
  const caches = {
    async open(name: string) {
      if (!stores.has(name)) stores.set(name, new FakeCache(stores instanceof Storage ? stores : undefined));
      return stores.get(name)!;
    },
    async keys() {
      return [...stores.keys()];
    },
    async has(name: string) {
      return stores.has(name);
    },
    async delete(name: string) {
      return stores.delete(name);
    },
  };
  const network = { ...(opts.network ?? {}) };
  // The browser's HTTP cache: what a plain fetch gets first; `cache: "reload"`
  // passes it by, `only-if-cached` gets nothing else (a network error without it).
  const httpCache = { ...(opts.httpCache ?? {}) };
  const fetched: string[] = [];
  const fetch = async (input: Request | string, init?: { cache?: string }) => {
    const url = new URL(typeof input === "string" ? input : input.url, ORIGIN);
    const reload = init?.cache === "reload";
    const cachedOnly = init?.cache === "only-if-cached";
    fetched.push(`${url.pathname}${reload ? " (reload)" : cachedOnly ? " (only-if-cached)" : ""}`);
    opts.onFetch?.(url.pathname);
    await opts.hold?.(url.pathname);
    if (!reload && httpCache[url.pathname] !== undefined) return new Response(httpCache[url.pathname], { headers: JS });
    if (cachedOnly) throw new TypeError("Failed to fetch");
    const answer = network[url.pathname];
    if (answer === undefined) throw new TypeError("Failed to fetch");
    if (typeof answer === "number") return new Response("not found", { status: answer });
    const [body, headers, as] = answer;
    const res = new Response(body, { status: as?.status ?? 200, headers });
    if (as?.url !== undefined) Object.defineProperty(res, "url", { value: as.url });
    if (as?.redirected) Object.defineProperty(res, "redirected", { value: true });
    return res;
  };
  const listeners = new Map<string, Listener[]>();
  const opened: string[] = [];
  const posted: unknown[] = [];
  const windows: { focus(): Promise<void>; postMessage(m: unknown): void }[] = [];
  let skipped = false;
  const self = {
    location: new URL(`${ORIGIN}/sw.js`),
    addEventListener(type: string, fn: Listener) {
      listeners.set(type, [...(listeners.get(type) ?? []), fn]);
    },
    skipWaiting: async () => void (skipped = true),
    registration: { showNotification: async () => undefined },
    clients: {
      claim: async () => undefined,
      matchAll: async () => windows,
      openWindow: async (url: string) => void opened.push(url),
    },
  };
  new Function("self", "caches", "fetch", "crypto", "navigator", text)(self, caches, fetch, globalThis.crypto, opts.navigator ?? {});

  /** Dispatch `type` and wait for everything it waits on; the response, for a fetch. */
  async function dispatch(type: string, extra: Record<string, unknown> = {}): Promise<Response | undefined> {
    const waits: Promise<unknown>[] = [];
    let responded: Promise<Response> | undefined;
    const event = { ...extra, waitUntil: (p: Promise<unknown>) => void waits.push(p), respondWith: (p: Promise<Response>) => void (responded = p) };
    for (const fn of listeners.get(type) ?? []) fn(event);
    const res = responded ? await responded : undefined;
    // A promise waited on may add another (a fetch puts its copy once it has the response).
    for (let i = 0; i < waits.length; i++) await waits[i];
    return res;
  }
  return {
    stores,
    network,
    httpCache,
    fetched,
    opened,
    posted,
    windows,
    /** Whether it asked to take over at once (`skipWaiting`). */
    get skipped() {
      return skipped;
    },
    cacheName: own,
    cache: () => caches.open(own),
    install: () => dispatch("install"),
    activate: () => dispatch("activate"),
    get: (path: string) => dispatch("fetch", { request: new Request(`${ORIGIN}${path}`) }),
    /** A request as a page makes it, its headers and all. */
    request: (request: Request) => dispatch("fetch", { request }),
    navigate: (path: string) => dispatch("fetch", { request: { url: `${ORIGIN}${path}`, method: "GET", mode: "navigate" } }),
    tap: (url: unknown, tag?: string) => dispatch("notificationclick", { notification: { close() {}, tag, data: { url } } }),
  };
}

test("an asset whose bytes are its build's is fetched, cached and served from the cache", async () => {
  const sw = worker({ network: { "/assets/app-1.js": [APP, JS] } });
  const first = await sw.get("/assets/app-1.js");
  assert.equal(await first!.text(), APP);
  assert.equal(await (await sw.cache()).text("/assets/app-1.js"), APP);
  delete sw.network["/assets/app-1.js"];
  const again = await sw.get("/assets/app-1.js");
  assert.equal(await again!.text(), APP, "from the cache, the network gone");
});

test("a tampered copy in the cache is never served: it is deleted and the asset fetched again", async () => {
  const sw = worker({ network: { "/assets/vendor-1.js": [VENDOR, JS] } });
  // What a page's script (or an earlier delivery) put there, under the stable vendor name.
  await (await sw.cache()).put("/assets/vendor-1.js", new Response(EVIL, { headers: JS }));
  const res = await sw.get("/assets/vendor-1.js");
  assert.equal(await res!.text(), VENDOR);
  assert.equal(await (await sw.cache()).text("/assets/vendor-1.js"), VENDOR, "the good copy replaced it");
});

test("a tampered asset from the network is refused and never cached", async () => {
  const sw = worker({ network: { "/assets/app-1.js": [EVIL, JS] } });
  const res = await sw.get("/assets/app-1.js");
  assert.equal(res!.status, 502);
  assert.doesNotMatch(await res!.text(), /evil/);
  assert.equal(await (await sw.cache()).match("/assets/app-1.js", { ignoreVary: true }), undefined);
  assert.deepEqual(sw.fetched, ["/assets/app-1.js", "/assets/app-1.js (reload)"], "asked the network itself once more");
});

test("a bad copy in the browser's HTTP cache is passed by for the network's", async () => {
  const sw = worker({ network: { "/assets/app-1.js": [APP, JS] }, httpCache: { "/assets/app-1.js": EVIL } });
  const res = await sw.get("/assets/app-1.js");
  assert.equal(await res!.text(), APP);
  assert.equal(await (await sw.cache()).text("/assets/app-1.js"), APP);
});

test("HTML answered for an asset is neither served as it nor cached; a 404 passes through", async () => {
  const sw = worker({ network: { "/assets/app-1.js": [SHELL, HTML], "/assets/vendor-1.js": 404 } });
  assert.equal((await sw.get("/assets/app-1.js"))!.status, 502);
  assert.equal((await sw.get("/assets/vendor-1.js"))!.status, 404);
  assert.equal((await (await sw.cache()).keys()).length, 0);
});

test("an asset the build does not list comes from the network and is never kept; a cached copy of it is dropped", async () => {
  const sw = worker({ network: { "/assets/newer-2.js": ["newer", JS] } });
  await (await sw.cache()).put("/assets/newer-2.js", new Response(EVIL, { headers: JS }));
  const res = await sw.get("/assets/newer-2.js");
  assert.equal(await res!.text(), "newer");
  assert.equal(await (await sw.cache()).match("/assets/newer-2.js", { ignoreVary: true }), undefined);
});

test("an unlisted /assets/* path answered with 200 text/html is normalized to 404 no-store", async () => {
  const sw = worker({ network: { "/assets/stale-0.js": [SHELL, HTML] } });
  const res = await sw.get("/assets/stale-0.js");
  assert.equal(res!.status, 404);
  assert.equal(res!.headers.get("cache-control"), "no-store");
  assert.equal(await (await sw.cache()).match("/assets/stale-0.js", { ignoreVary: true }), undefined);
});

test("install precaches the shell and the boot set only with the listed bytes, replacing a tampered copy, and fails without them", async () => {
  const sw = worker({ precache: ["/assets/app-1.js", "/assets/vendor-1.js"], network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
  await (await sw.cache()).put("/assets/app-1.js", new Response(EVIL, { headers: JS }));
  await sw.install();
  assert.equal(sw.skipped, true);
  assert.equal(await (await sw.cache()).text("/"), SHELL);
  assert.equal(await (await sw.cache()).text("/assets/app-1.js"), APP);
  assert.equal(await (await sw.cache()).text("/assets/vendor-1.js"), VENDOR);

  // Bytes that are not the listed ones, from the network as from the HTTP cache: never kept, and the install fails.
  const tampered = worker({ precache: ["/assets/app-1.js", "/assets/vendor-1.js"], network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [EVIL, JS] } });
  await assert.rejects(tampered.install(), /vendor-1\.js/);
  assert.equal(tampered.skipped, false);
  assert.equal(await (await tampered.cache()).match("/assets/vendor-1.js", { ignoreVary: true }), undefined);
});

test("install precaches the translations of the languages this browser shows, with the listed bytes, and no other's", async () => {
  const ZH = "export default { settings: '设置' }";
  const JA = "export default { settings: '設定' }";
  const languages = {
    "zh-CN": { prefix: "/assets/lang-zh-CN-", files: ["/assets/lang-zh-CN-2.js"] },
    ja: { prefix: "/assets/lang-ja-", files: ["/assets/lang-ja-2.js"] },
  };
  const table = { "/assets/app-1.js": sha(APP), "/assets/lang-zh-CN-2.js": sha(ZH), "/assets/lang-ja-2.js": sha(JA) };
  const languageFetches = (sw: { fetched: string[] }) => sw.fetched.filter((f) => f.includes("/lang-") && !f.endsWith("(only-if-cached)"));

  // The first install: the page fetched its zh-CN translations before any worker saw its requests.
  const first = worker({ precache: ["/assets/app-1.js"], languages, table, httpCache: { "/assets/app-1.js": APP, "/assets/lang-zh-CN-2.js": ZH }, network: { "/sessions": [SHELL, HTML], "/assets/lang-ja-2.js": [JA, JS] } });
  await first.install();
  assert.equal(await (await first.cache()).text("/assets/lang-zh-CN-2.js"), ZH, "from the HTTP cache");
  assert.equal(await (await first.cache()).match("/assets/lang-ja-2.js", { ignoreVary: true }), undefined);
  assert.deepEqual(languageFetches(first), ["/assets/lang-zh-CN-2.js"], "ja not fetched at all");

  // A release: the older build's ja chunk in its cache says this browser shows ja; the new one comes before the reload.
  const update = worker({ precache: ["/assets/app-1.js"], languages, table, network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/lang-ja-2.js": [JA, JS], "/assets/lang-zh-CN-2.js": [ZH, JS] } });
  const older = new FakeCache();
  await older.put("/assets/lang-ja-1.js", new Response("export default {}", { headers: JS }));
  update.stores.set(`${CACHE}-older`, older);
  await update.install();
  assert.equal(await (await update.cache()).text("/assets/lang-ja-2.js"), JA);
  assert.deepEqual(languageFetches(update), ["/assets/lang-ja-2.js"], "zh-CN not fetched at all");
  await update.activate();
  assert.deepEqual([...update.stores.keys()], [update.cacheName], "the older build's cache goes on activate");
  assert.equal(await (await update.cache()).match("/assets/lang-ja-1.js", { ignoreVary: true }), undefined, "and its chunk with it");

  // An English reader's browser: none.
  const english = worker({ precache: ["/assets/app-1.js"], languages, table, network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/lang-ja-2.js": [JA, JS], "/assets/lang-zh-CN-2.js": [ZH, JS] } });
  await english.install();
  assert.deepEqual(languageFetches(english), []);
  assert.deepEqual(await (await english.cache()).paths(), ["/", BEFORE, "/assets/app-1.js"], "and the install's note");

  // Bytes that are not the listed ones are not kept, from either cache or the network, and the install fails.
  const tampered = worker({ precache: [], languages, table, httpCache: { "/assets/lang-zh-CN-2.js": EVIL }, network: { "/sessions": [SHELL, HTML], "/assets/lang-zh-CN-2.js": [EVIL, JS] } });
  await assert.rejects(tampered.install(), /lang-zh-CN-2\.js/);
  assert.equal(await (await tampered.cache()).match("/assets/lang-zh-CN-2.js", { ignoreVary: true }), undefined);
});

test("install precaches cloud translation chunks on hub-served pages only so offline cloud opens stay translated", async () => {
  const ZH_BOOT = "export default { settings: '设置' }";
  const ZH_CLOUD = "export default { 'my devices': '我的设备' }";
  const JA_BOOT = "export default { settings: '設定' }";
  const JA_CLOUD = "export default { 'my devices': 'マイデバイス' }";
  const languages = {
    "zh-CN": {
      prefix: "/assets/lang-zh-CN-",
      files: ["/assets/lang-zh-CN-2.js"],
      cloud: { prefix: "/assets/lang-cloud-zh-CN-", files: ["/assets/lang-cloud-zh-CN-2.js"] },
    },
    ja: {
      prefix: "/assets/lang-ja-",
      files: ["/assets/lang-ja-2.js"],
      cloud: { prefix: "/assets/lang-cloud-ja-", files: ["/assets/lang-cloud-ja-2.js"] },
    },
  };
  const table = {
    "/assets/app-1.js": sha(APP),
    "/assets/cloud-1.js": sha(VENDOR),
    "/assets/lang-zh-CN-2.js": sha(ZH_BOOT),
    "/assets/lang-cloud-zh-CN-2.js": sha(ZH_CLOUD),
    "/assets/lang-ja-2.js": sha(JA_BOOT),
    "/assets/lang-cloud-ja-2.js": sha(JA_CLOUD),
  };
  const network: Record<string, [string, Record<string, string>]> = {
    "/assets/app-1.js": [APP, JS],
    "/assets/cloud-1.js": [VENDOR, JS],
    "/assets/lang-zh-CN-2.js": [ZH_BOOT, JS],
    "/assets/lang-cloud-zh-CN-2.js": [ZH_CLOUD, JS],
    "/assets/lang-ja-2.js": [JA_BOOT, JS],
    "/assets/lang-cloud-ja-2.js": [JA_CLOUD, JS],
  };

  // Hub-served page after an upgrade (its shell carries the hub's marker): install precaches BOTH boot and cloud chunks for zh-CN, not ja.
  const hubSw = worker({
    precache: ["/assets/app-1.js"],
    precacheCloud: ["/assets/cloud-1.js"],
    languages,
    table,
    navigator: { languages: ["zh-CN"], language: "zh-CN" },
    network: { ...network, "/sessions": [marked(CANONICAL_HUB), HTML] },
  });
  await hubSw.install();
  await hubSw.activate();
  assert.equal(await (await hubSw.cache()).text("/assets/lang-zh-CN-2.js"), ZH_BOOT);
  assert.equal(await (await hubSw.cache()).text("/assets/lang-cloud-zh-CN-2.js"), ZH_CLOUD, "cloud chunk precached on hub");
  assert.equal(await (await hubSw.cache()).match("/assets/lang-cloud-ja-2.js", { ignoreVary: true }), undefined, "unshown language cloud chunk skipped");
  // Going offline afterwards still serves the cloud translation chunk cleanly.
  for (const p of Object.keys(hubSw.network)) delete hubSw.network[p];
  assert.equal(await (await hubSw.get("/assets/lang-cloud-zh-CN-2.js"))!.text(), ZH_CLOUD);

  // Local page (not served by hub): only boot lang-zh-CN is precached, never lang-cloud-zh-CN.
  const localSw = worker({
    precache: ["/assets/app-1.js"],
    precacheCloud: ["/assets/cloud-1.js"],
    languages,
    table,
    navigator: { languages: ["zh-CN"], language: "zh-CN" },
    network: { ...network, "/sessions": [SHELL, HTML] },
  });
  await localSw.install();
  assert.equal(await (await localSw.cache()).text("/assets/lang-zh-CN-2.js"), ZH_BOOT);
  assert.equal(await (await localSw.cache()).match("/assets/lang-cloud-zh-CN-2.js", { ignoreVary: true }), undefined, "local page skips cloud chunk");
});

test("the first release with per-language chunks, or after the kill switch: the language the browser's own languages pick is precached", async () => {
  const ZH = "export default { settings: '設定' }";
  const languages = {
    "zh-CN": { prefix: "/assets/lang-zh-CN-", files: ["/assets/lang-zh-CN-2.js"] },
    "zh-TW": { prefix: "/assets/lang-zh-TW-", files: ["/assets/lang-zh-TW-2.js"] },
  };
  const table = { "/assets/app-2.js": sha(APP), "/assets/lang-zh-CN-2.js": sha("zh-CN"), "/assets/lang-zh-TW-2.js": sha(ZH) };
  // The older build's worker kept its boot set, no language chunk among it; the page never fetched this build's.
  const sw = worker({ precache: ["/assets/app-2.js"], languages, table, navigator: { languages: ["fr-FR", "zh-HK", "en"], language: "fr-FR" }, network: { "/sessions": [SHELL, HTML], "/assets/app-2.js": [APP, JS], "/assets/lang-zh-TW-2.js": [ZH, JS], "/assets/lang-zh-CN-2.js": ["zh-CN", JS] } });
  await (await sw.cache()).put("/assets/app-1.js", new Response(APP, { headers: JS }));
  await sw.install();
  await sw.activate();
  assert.equal(await (await sw.cache()).text("/assets/lang-zh-TW-2.js"), ZH);
  assert.equal(await (await sw.cache()).match("/assets/lang-zh-CN-2.js", { ignoreVary: true }), undefined);
  // Offline, the reload after it finds its words.
  for (const path of Object.keys(sw.network)) delete sw.network[path];
  assert.equal(await (await sw.get("/assets/lang-zh-TW-2.js"))!.text(), ZH);
});

test("the worker picks the browser's language by the page's own rule (match.ts)", async () => {
  const languages = {
    "zh-CN": { prefix: "/assets/lang-zh-CN-", files: ["/assets/lang-zh-CN-2.js"] },
    "zh-TW": { prefix: "/assets/lang-zh-TW-", files: ["/assets/lang-zh-TW-2.js"] },
    ja: { prefix: "/assets/lang-ja-", files: ["/assets/lang-ja-2.js"] },
  };
  const table = Object.fromEntries(Object.keys(languages).map((lang) => [`/assets/lang-${lang}-2.js`, sha(lang)]));
  const network = Object.fromEntries(Object.keys(languages).map((lang): [string, [string, Record<string, string>]] => [`/assets/lang-${lang}-2.js`, [lang, JS]]));
  const cases: [string[] | undefined, string][] = [
    [["zh-CN"], "zh-CN"],
    [["zh-Hant-TW"], "zh-CN"],
    [["zh-Hans-HK", "ja"], "zh-CN"],
    [["zh_TW"], "zh-CN"],
    [["ZH-hk"], "zh-CN"],
    [["zh-MO", "en"], "zh-CN"],
    [["fr-FR", "ja-JP", "zh-CN"], "zh-CN"],
    [["de-DE", "zh-Hant", "ja"], "zh-CN"],
    [["en-US", "zh-CN"], "zh-CN"],
    [["ko-KR", "es"], "zh-CN"],
    [[], "zh-CN"],
    [undefined, "ja"],
    [["", "yue-Hant-HK", "jav"], "zh-CN"],
    [["ko-KR"], "fr"],
  ];
  for (const [languagesOfBrowser, language] of cases) {
    const sw = worker({ precache: [], languages, table, network: { ...network, "/sessions": [SHELL, HTML] }, navigator: { languages: languagesOfBrowser, language } });
    await sw.install();
    const kept = (await (await sw.cache()).keys()).flatMap((r) => /lang-([\w-]+)-2\.js$/.exec(new URL(r.url).pathname)?.[1] ?? []);
    const want = pickLanguage([...(languagesOfBrowser ?? []), language]);
    assert.deepEqual(kept, want === "en" ? [] : [want], `${JSON.stringify(languagesOfBrowser)} / ${language}: the page shows ${want}`);
  }
});

test("install precaches the cloud app's chunks too, only on a page a hub serves: the shell it fetches says", async () => {
  const CLOUD = "export const cloud = 1;";
  const table = { "/assets/app-1.js": sha(APP), "/assets/cloud-app-1.js": sha(CLOUD) };
  const network = { "/assets/app-1.js": [APP, JS], "/assets/cloud-app-1.js": [CLOUD, JS] } as Record<string, [string, Record<string, string>]>;
  const opts = { table, precache: ["/assets/app-1.js"], precacheCloud: ["/assets/cloud-app-1.js"] };
  // A shell with a hub's marker: its page boots from the cloud chunks too.
  const hub = worker({ ...opts, network: { ...network, "/sessions": [marked(), HTML] } });
  await hub.install();
  assert.equal(await (await hub.cache()).text("/assets/cloud-app-1.js"), CLOUD);
  assert.equal(await (await hub.cache()).text("/assets/app-1.js"), APP);
  assert.deepEqual(hub.fetched, ["/sessions", "/assets/app-1.js", "/assets/cloud-app-1.js"]);
  // A local server's shell (no marker): only the local app's boot, whatever an earlier shell said.
  const local = worker({ ...opts, network: { ...network, "/sessions": [SHELL, HTML] } });
  await (await local.cache()).put("/", new Response(marked(), { headers: HTML }));
  await local.install();
  assert.equal(await (await local.cache()).text("/assets/app-1.js"), APP);
  assert.equal(await (await local.cache()).match("/assets/cloud-app-1.js", { ignoreVary: true }), undefined);
  assert.deepEqual(local.fetched, ["/sessions", "/assets/app-1.js"]);
  // A hub's page that loaded the cloud chunk before any worker saw its requests: from the HTTP cache.
  const firstHub = worker({ ...opts, network: { "/sessions": [marked(), HTML], "/assets/app-1.js": [APP, JS] }, httpCache: { "/assets/cloud-app-1.js": CLOUD } });
  await firstHub.install();
  assert.equal(await (await firstHub.cache()).text("/assets/cloud-app-1.js"), CLOUD, "from the HTTP cache");
  assert.equal(await (await firstHub.cache()).text("/assets/app-1.js"), APP);
});

test("activate drops other caches, unlisted and tampered assets, a foreign shell and anything else", async () => {
  const sw = worker({ network: { "/sessions": [marked(), HTML] } });
  const cache = await sw.cache();
  await cache.put("/assets/app-1.js", new Response(APP, { headers: JS }));
  await cache.put("/assets/vendor-1.js", new Response(EVIL, { headers: JS }));
  await cache.put("/assets/old-0.js", new Response("old", { headers: JS }));
  await cache.put("/__rh-sw/listed", new Response("{}", { headers: { "content-type": "application/json" } }));
  await cache.put("/", new Response(marked().replace("<title>Droppen</title>", "<title>Droppen</title><script>evil()</script>"), { headers: HTML }));
  sw.stores.set("rh-sw-v0-older", new FakeCache());
  await sw.install();
  await sw.activate();
  assert.deepEqual([...sw.stores.keys()], [sw.cacheName]);
  assert.deepEqual(await cache.paths(), ["/", BEFORE, "/assets/app-1.js"], "and its install's note, which stays");
  assert.equal(await cache.text("/"), marked(), "the shell seeded from the network, this build's");
});

test("activate carries this build's assets from the old cache before dropping it", async () => {
  const LANG = "console.log('ja')";
  const sw = worker({
    table: { "/assets/app-1.js": sha(APP), "/assets/lang-ja-1.js": sha(LANG) },
    network: { "/sessions": [SHELL, HTML] },
    source: withCache("droppen-sw-v1"),
  });
  const old = new FakeCache();
  await old.put("/assets/app-1.js", new Response(APP, { headers: JS }));
  await old.put("/assets/lang-ja-1.js", new Response(LANG, { headers: JS }));
  await old.put("/assets/gone-1.js", new Response("an older build's", { headers: JS }));
  await old.put("/", new Response(legacyMarked(), { headers: HTML }));
  sw.stores.set("rh-sw-v1", old);

  await sw.install();
  await sw.activate();
  const cache = await sw.cache();
  assert.equal(await cache.text("/assets/app-1.js"), APP, "a boot asset is carried over");
  assert.equal(await cache.text("/assets/lang-ja-1.js"), LANG, "and a language chunk the page had");
  assert.equal(await cache.match("/assets/gone-1.js", { ignoreVary: true }), undefined, "not a path this build lists");
  assert.equal(await cache.text("/"), SHELL, "the old shell is not this build's: its own is");
  assert.equal(sw.stores.has("rh-sw-v1"), false, "the old cache is gone");
});

/** Two releases: A, installed here and opening offline, and B, the one after it, which keeps the vendor chunk as it was. */
const SHELL_B = SHELL.replace("app-1", "app-2");
const APP_B = "console.log('the app, release B')";
const RELEASE_A = { build: "a", shell: sha(SHELL), precache: ["/assets/app-1.js", "/assets/vendor-1.js"], table: { "/assets/app-1.js": sha(APP), "/assets/vendor-1.js": sha(VENDOR) } };
const RELEASE_B = { build: "b", shell: sha(SHELL_B), precache: ["/assets/app-2.js", "/assets/vendor-1.js"], table: { "/assets/app-2.js": sha(APP_B), "/assets/vendor-1.js": sha(VENDOR) } };

/** Release A's worker, installed, in charge and offline: it opens the app from its cache. */
async function releaseA(stores: Map<string, FakeCache>) {
  const a = worker({ ...RELEASE_A, stores, network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
  await a.install();
  await a.activate();
  for (const path of Object.keys(a.network)) delete a.network[path];
  assert.equal(await (await a.navigate("/sessions"))!.text(), SHELL, "A opens offline");
  return a;
}

/** What the browser does with an update: install it, and let it take over only when that worked. The worker in charge after. */
async function update<W extends { install(): Promise<unknown>; activate(): Promise<unknown> }>(current: W, next: W): Promise<W> {
  if (!(await next.install().then(() => true, () => false))) return current;
  await next.activate();
  return next;
}

test("an update cut off before it has what it boots from never takes over, and the release before still opens offline", async () => {
  const cutOff: [string, Record<string, [string, Record<string, string>]>][] = [
    ["right after its sw.js", {}],
    ["after the new app chunk, before the shell", { "/assets/app-2.js": [APP_B, JS] }],
    ["after the shell, before the new app chunk", { "/sessions": [SHELL_B, HTML] }],
  ];
  for (const [when, network] of cutOff) {
    const stores = new Map<string, FakeCache>();
    const a = await releaseA(stores);
    const b = worker({ ...RELEASE_B, stores, network });
    const now = await update(a, b);
    // Reopened offline: whichever worker is in charge answers.
    assert.equal(await (await now.navigate("/sessions"))!.text(), SHELL, `${when}: A's shell still opens offline`);
    assert.equal(await (await now.get("/assets/app-1.js"))!.text(), APP, `${when}: and what it boots from`);
    assert.equal(await (await now.get("/assets/vendor-1.js"))!.text(), VENDOR, when);
    assert.equal(now, a, `${when}: B's install failed`);
    assert.equal(b.skipped, false, `${when}: and B never asked to take over`);
  }
});

test("an install answered with a shell that is not its build's fails: the release before stays in charge", async () => {
  const stores = new Map<string, FakeCache>();
  const a = await releaseA(stores);
  // The server already on a release after B, or something between rewriting the page.
  for (const shell of [SHELL.replace("app-1", "app-3"), SHELL_B.replace("</body>", "<script>evil()</script></body>")]) {
    const b = worker({ ...RELEASE_B, stores, network: { "/sessions": [shell, HTML], "/assets/app-2.js": [APP_B, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
    assert.equal(await update(a, b), a);
    assert.equal(await (await a.navigate("/sessions"))!.text(), SHELL);
  }
});

test("an update with everything it boots from takes over, and only then drops the release before's cache", async () => {
  const stores = new Map<string, FakeCache>();
  const a = await releaseA(stores);
  // The unchanged vendor chunk is not on the network: it comes from A's cache.
  const b = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  await b.install();
  assert.equal(b.skipped, true, "a complete install asks to take over");
  assert.equal(await (await b.cache()).text("/"), SHELL_B, "the install keeps B's shell");
  assert.equal(await (await b.cache()).text("/assets/app-2.js"), APP_B);
  assert.equal(await (await b.cache()).text("/assets/vendor-1.js"), VENDOR, "an unchanged asset is carried from A's cache");
  assert.deepEqual(
    b.fetched.filter((f) => f.startsWith("/assets/")),
    ["/assets/app-2.js"],
    "and not fetched again",
  );
  assert.equal(await (await a.cache()).text("/"), SHELL, "A's cache is untouched until B takes over");

  await b.activate();
  assert.deepEqual([...stores.keys()], [b.cacheName], "then the release before's cache goes");
  for (const path of Object.keys(b.network)) delete b.network[path];
  assert.equal(await (await b.navigate("/sessions"))!.text(), SHELL_B, "B opens offline");
  assert.equal(await (await b.get("/assets/app-2.js"))!.text(), APP_B);
  assert.equal(await (await b.get("/assets/vendor-1.js"))!.text(), VENDOR);
});

test("the cache every build shared before is left alone by an update that fails, and carried by one that takes over", async () => {
  const stores = new Map<string, FakeCache>();
  // What a worker from before builds had their own caches kept, in the one cache they all shared.
  const shared = new FakeCache();
  await shared.put("/", new Response(SHELL, { headers: HTML }));
  await shared.put("/assets/app-1.js", new Response(APP, { headers: JS }));
  await shared.put("/assets/vendor-1.js", new Response(VENDOR, { headers: JS }));
  stores.set(CACHE, shared);

  const offline = worker({ ...RELEASE_B, stores });
  await assert.rejects(offline.install());
  assert.equal(stores.get(CACHE), shared);
  assert.deepEqual(
    (await shared.keys()).map((r) => new URL(r.url).pathname),
    ["/", "/assets/app-1.js", "/assets/vendor-1.js"],
    "the shared cache still opens the release before offline",
  );

  const online = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  await online.install();
  await online.activate();
  assert.deepEqual([...stores.keys()], [online.cacheName]);
  assert.equal(await (await online.cache()).text("/assets/vendor-1.js"), VENDOR, "carried from the shared cache");
  assert.equal(await (await online.cache()).match("/assets/app-1.js", { ignoreVary: true }), undefined, "not this build's");
});

test("an install whose cache is deleted under it (an earlier worker's activate) fails rather than take over without it", async () => {
  const stores = new Map<string, FakeCache>();
  const a = await releaseA(stores);
  const b = worker({
    ...RELEASE_B,
    stores,
    network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] },
    onFetch: (path) => void (path === "/assets/app-2.js" && stores.delete(b.cacheName)),
  });
  await assert.rejects(b.install(), /lost/);
  assert.equal(b.skipped, false);
  assert.equal(await (await a.navigate("/sessions"))!.text(), SHELL, "A is still in charge, and opens offline");
});

/** The worker's source with CACHE set to `name`: of that line whatever the source names today. */
function withCache(name: string) {
  const text = SOURCE.replace(/^const CACHE = "[^"]+";$/m, `const CACHE = ${JSON.stringify(name)};`);
  assert.match(text, new RegExp(`^const CACHE = "${name}";$`, "m"));
  return text;
}

/** What earlier lines left: the cache all builds shared, one build's own, and the name before both — each with the vendor chunk and a lazy one. */
async function earlierLines(stores: Map<string, FakeCache>) {
  const LAZY = "export const lazy = 1;";
  for (const name of ["rh-sw-v1", "droppen-sw-v1", "droppen-sw-v1-a"]) {
    const cache = new FakeCache();
    await cache.put("/assets/vendor-1.js", new Response(VENDOR, { headers: JS }));
    await cache.put("/assets/lazy-1.js", new Response(LAZY, { headers: JS }));
    stores.set(name, cache);
  }
  return { ...RELEASE_B.table, "/assets/lazy-1.js": sha(LAZY) };
}

test("the first line carries what this build lists from the oldest cache name, and the next line takes nothing from it", async () => {
  const v1 = new Map<string, FakeCache>();
  const table = await earlierLines(v1);
  const first = worker({ ...RELEASE_B, table, stores: v1, source: withCache("droppen-sw-v1"), network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  await first.install();
  await first.activate();
  assert.equal(first.cacheName, "droppen-sw-v1-b");
  assert.deepEqual([...v1.keys()], [first.cacheName]);
  assert.equal(await (await first.cache()).text("/assets/lazy-1.js"), "export const lazy = 1;", "carried from them");

  const v2 = new Map<string, FakeCache>();
  await earlierLines(v2);
  const next = worker({ ...RELEASE_B, table, stores: v2, source: withCache("droppen-sw-v2"), network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  await assert.rejects(next.install(), "not on the network, and taken from none of them");
  next.network["/assets/vendor-1.js"] = [VENDOR, JS];
  await next.install();
  await next.activate();
  assert.equal(next.cacheName, "droppen-sw-v2-b");
  assert.deepEqual([...v2.keys()], [next.cacheName], "every cache before it goes");
  assert.equal(await (await next.cache()).match("/assets/lazy-1.js", { ignoreVary: true }), undefined, "a lazy chunk is carried from none of them");
});

test("the kill switch: the worker as it is, CACHE bumped by hand, takes nothing from any cache before it", async () => {
  const NEXT = CACHE.replace(/\d+$/, (n) => String(Number(n) + 1));
  assert.notEqual(NEXT, CACHE);
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  const table = await earlierLines(stores);
  await stores.get(RELEASE_A_CACHE)!.put("/assets/lazy-1.js", new Response("export const lazy = 1;", { headers: JS }));
  const b = worker({ ...RELEASE_B, table, stores, source: withCache(NEXT), network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  await assert.rejects(b.install());
  assert.ok(b.fetched.includes("/assets/vendor-1.js"), "the unchanged vendor chunk was asked of the network");
  b.network["/assets/vendor-1.js"] = [VENDOR, JS];
  await b.install();
  await b.activate();
  assert.equal(b.cacheName, `${NEXT}-b`);
  assert.deepEqual([...stores.keys()], [b.cacheName], "and every cache before it goes");
  assert.equal(await (await b.cache()).match("/assets/lazy-1.js", { ignoreVary: true }), undefined, "a lazy chunk is not carried from any of them");
});

/** A's cache's name (`releaseA`'s build). */
const RELEASE_A_CACHE = `${CACHE}-${RELEASE_A.build}`;

/** B installed (online), then the network gone: what the browser activates next. */
async function installedB(stores: Map<string, FakeCache>, extra: Partial<Parameters<typeof worker>[0]> = {}) {
  const b = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] }, ...extra });
  await b.install();
  const network = { ...b.network };
  for (const path of Object.keys(b.network)) delete b.network[path];
  return { b, online: () => Object.assign(b.network, network) };
}

test("a build whose cache lost its shell or a boot chunk after its install lets go of nothing; a navigation makes it whole, deleting nothing", async () => {
  const lose: [string, (stores: Map<string, FakeCache>, b: ReturnType<typeof worker>) => Promise<unknown>][] = [
    ["its whole cache", async (stores, b) => stores.delete(b.cacheName)],
    ["only its own entry chunk", async (_, b) => (await b.cache()).delete("/assets/app-2.js", { ignoreVary: true })],
    ["only its shell", async (_, b) => (await b.cache()).delete("/")],
  ];
  for (const [what, loss] of lose) {
    const stores = new Map<string, FakeCache>();
    const a = await releaseA(stores);
    const { b, online } = await installedB(stores);
    await loss(stores, b);
    // Taking over offline: nothing to make its cache whole with.
    await b.activate();
    assert.ok(stores.has(RELEASE_A_CACHE), `${what}: A's cache is kept`);
    assert.equal(await (await a.cache()).text("/"), SHELL, what);
    assert.equal(await (await a.cache()).text("/assets/app-1.js"), APP, what);
    // Back online, the next navigation makes B's cache whole, and lets go of no other: only an activate does.
    online();
    await b.navigate("/sessions");
    assert.deepEqual([...stores.keys()].sort(), [RELEASE_A_CACHE, b.cacheName].sort(), `${what}: A's cache still there`);
    for (const path of Object.keys(b.network)) delete b.network[path];
    assert.equal(await (await b.navigate("/sessions"))!.text(), SHELL_B, `${what}: B opens offline`);
    assert.equal(await (await b.get("/assets/app-2.js"))!.text(), APP_B, what);
    assert.equal(await (await b.get("/assets/vendor-1.js"))!.text(), VENDOR, what);
  }
});

test("a shell written over the install's with another mode: the install fails, and activate wants that mode's boot set", async () => {
  const CLOUD = "export const cloud = 2;";
  const cloud = { precacheCloud: ["/assets/cloud-2.js"], table: { ...RELEASE_B.table, "/assets/cloud-2.js": sha(CLOUD) } };
  const markedB = SHELL_B.replace("<head>", '<head><meta name="droppen-hub" content="wss://droppen.test" />');
  // During the install: the local shell it fetched is replaced by this build's shell with a hub's marker.
  {
    const stores = new Map<string, FakeCache>();
    const a = await releaseA(stores);
    let b: ReturnType<typeof worker>;
    b = worker({
      ...RELEASE_B,
      ...cloud,
      stores,
      network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS], "/assets/vendor-1.js": [VENDOR, JS] },
      onFetch: (path) => {
        if (path === "/assets/app-2.js") void b.cache().then((c) => c.put("/", new Response(markedB, { headers: HTML })));
      },
    });
    assert.equal(await update(a, b), a, "read back against the shell it fetched: not this install's");
    assert.equal(stores.has(b.cacheName), false, "and its cache is gone");
  }
  // After it, before activate: the marked shell wants the cloud chunk, which is not there and not to be had offline.
  {
    const stores = new Map<string, FakeCache>();
    await releaseA(stores);
    const { b, online } = await installedB(stores, cloud);
    await (await b.cache()).put("/", new Response(markedB, { headers: HTML }));
    await b.activate();
    assert.ok(stores.has(RELEASE_A_CACHE), "A's cache is kept");
    assert.equal(await (await b.cache()).text("/"), markedB, "the marked shell is this build's: kept, its cloud chunk wanted");
    online();
    b.network["/sessions"] = [markedB, HTML];
    b.network["/assets/cloud-2.js"] = [CLOUD, JS];
    await b.navigate("/sessions");
    assert.equal(await (await b.cache()).text("/assets/cloud-2.js"), CLOUD);
    assert.ok(stores.has(RELEASE_A_CACHE), "and deletes no cache");
  }
});

test("an asset is kept only with a content type of its kind, from its own URL, and rebuilt without the response's other headers", async () => {
  const CSS = "body { color: red }";
  const table = { ...RELEASE_B.table, "/assets/app-2.css": sha(CSS) };
  const precache = [...RELEASE_B.precache, "/assets/app-2.css"];
  const network = { "/sessions": [SHELL_B, HTML], "/assets/vendor-1.js": [VENDOR, JS], "/assets/app-2.css": [CSS, { "content-type": "text/css" }] } as Record<string, Answer>;
  const wrong: [string, Answer][] = [
    ["a script as CSS", [APP_B, { "content-type": "text/css" }]],
    ["a script as plain text", [APP_B, { "content-type": "text/plain" }]],
    ["a script from a redirect", [APP_B, JS, { redirected: true, url: `${ORIGIN}/elsewhere/app-2.js` }]],
    ["a script from another URL", [APP_B, JS, { url: `${ORIGIN}/assets/app-2.js?v=2` }]],
    ["a partial answer", [APP_B, JS, { status: 206 }]],
  ];
  for (const [what, answer] of wrong) {
    const sw = worker({ ...RELEASE_B, table, precache, network: { ...network, "/assets/app-2.js": answer } });
    await assert.rejects(sw.install(), `${what}: the install fails`);
    assert.equal(sw.stores.size, 0, `${what}: and keeps nothing`);
  }
  const css = worker({ ...RELEASE_B, table, precache, network: { ...network, "/assets/app-2.js": [APP_B, JS], "/assets/app-2.css": [CSS, JS] } });
  await assert.rejects(css.install(), "a stylesheet as a script");

  // Bytes right, but kept with headers that would stop a request matching them or misdescribe the body.
  const sw = worker({
    ...RELEASE_B,
    table,
    precache,
    network: { ...network, "/assets/app-2.js": [APP_B, { ...JS, vary: "Accept", "content-encoding": "br", "content-length": "9999" }] },
  });
  const old = new FakeCache();
  await old.put("/assets/vendor-1.js", new Response(VENDOR, { headers: { ...JS, vary: "Accept" } }));
  sw.stores.set(CACHE, old);
  await sw.install();
  for (const path of ["/assets/app-2.js", "/assets/vendor-1.js", "/assets/app-2.css"]) {
    const kept = (await (await sw.cache()).matchAll(path, { ignoreVary: true }));
    assert.equal(kept.length, 1, path);
    assert.ok(ownForm(kept[0]!), `${path}: its content type alone, and the worker's Vary`);
  }
  assert.deepEqual(
    sw.fetched.filter((f) => f.startsWith("/assets/")),
    ["/assets/app-2.js", "/assets/app-2.css"],
    "the vendor chunk carried, rebuilt, not fetched",
  );
});

test("only a listed asset's own URL is carried or kept: never a query's variant or another origin's copy", async () => {
  const LAZY = "export const lazy = 1;";
  const table = { ...RELEASE_B.table, "/assets/lazy-1.js": sha(LAZY) };
  const stores = new Map<string, FakeCache>();
  const shared = new FakeCache();
  await shared.put(`${ORIGIN}/assets/lazy-1.js?v=1`, new Response(LAZY, { headers: JS }));
  await shared.put(`${ORIGIN}/assets/lazy-1.js?`, new Response(LAZY, { headers: JS }));
  await shared.put("https://elsewhere.example/assets/lazy-1.js", new Response(LAZY, { headers: JS }));
  await shared.put("/assets/vendor-1.js", new Response(VENDOR, { headers: JS }));
  stores.set(CACHE, shared);
  const b = worker({ ...RELEASE_B, table, stores, network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  await b.install();
  await b.activate();
  assert.deepEqual(await (await b.cache()).paths(), ["/", BEFORE, "/assets/app-2.js", "/assets/vendor-1.js"]);
  // A page asking with a query, or an empty one: the network's answer, never kept.
  b.network["/assets/lazy-1.js"] = [LAZY, JS];
  for (const variant of ["/assets/lazy-1.js?v=2", "/assets/lazy-1.js?"]) {
    assert.equal(await (await b.get(variant))!.text(), LAZY, variant);
    assert.equal(await (await b.cache()).match(variant, { ignoreVary: true }), undefined, variant);
  }
  assert.equal(await (await b.cache()).match("/assets/lazy-1.js", { ignoreVary: true }), undefined);
  // Nor served from what a page kept under one.
  await (await b.cache()).put(`${ORIGIN}/assets/vendor-1.js?`, new Response(VENDOR, { headers: JS }));
  delete b.network["/assets/vendor-1.js"];
  await assert.rejects(b.get("/assets/vendor-1.js?"), "not this build's to serve: the network's, which has none");
  assert.equal(await (await b.cache()).match(`${ORIGIN}/assets/vendor-1.js?`, { ignoreVary: true }), undefined, "and dropped");
  // Its own URL: kept.
  assert.equal(await (await b.get("/assets/lazy-1.js"))!.text(), LAZY);
  assert.equal(await (await b.cache()).text("/assets/lazy-1.js"), LAZY);
});

test("a failed install gives its room back, as does one that died part way: the next release still fits", async () => {
  const pad = (s: string) => s.padEnd(1000, " ");
  const app = (n: number) => pad(`console.log('release ${n}')`);
  const big = (n: number) => pad(`export const big${n} = 1;`);
  const shell = (n: number) => SHELL.replace("app-1", `app-${n}`);
  const release = (n: number) => ({
    build: `r${n}`,
    shell: sha(shell(n)),
    precache: [`/assets/app-${n}.js`, `/assets/big-${n}.js`],
    table: { [`/assets/app-${n}.js`]: sha(app(n)), [`/assets/big-${n}.js`]: sha(big(n)) },
  });
  const online = (n: number) => ({ "/sessions": [shell(n), HTML], [`/assets/app-${n}.js`]: [app(n), JS], [`/assets/big-${n}.js`]: [big(n), JS] }) as Record<string, Answer>;
  // Room for two releases, not three.
  const stores = new Storage(5000);
  const a = worker({ ...release(1), stores, network: online(1) });
  await a.install();
  await a.activate();
  for (const path of Object.keys(a.network)) delete a.network[path];

  // B: cut off after its app chunk, before its big one.
  const b = worker({ ...release(2), stores, network: { ...online(2), "/assets/big-2.js": 404 } });
  assert.equal(await update(a, b), a);
  assert.equal(stores.has(b.cacheName), false, "B's room is given back");

  // B': as if the browser had closed part way: what it put there, its install's mark still on it.
  const dead = await new FakeCache(stores).installing();
  await dead.put("/", new Response(shell(2), { headers: HTML }));
  await dead.put("/assets/app-2.js", new Response(app(2), { headers: JS }));
  stores.set(`${CACHE}-r2`, dead);

  // C, fully online: it fits, and takes over.
  const c = worker({ ...release(3), stores, network: online(3) });
  assert.equal(await update(a, c), c);
  assert.deepEqual([...stores.keys()], [c.cacheName]);
  for (const path of Object.keys(c.network)) delete c.network[path];
  assert.equal(await (await c.navigate("/sessions"))!.text(), shell(3));

  // And while C was failing for want of room, A was untouched.
  const full = new Storage(3000);
  const a2 = worker({ ...release(1), stores: full, network: online(1) });
  await a2.install();
  await a2.activate();
  for (const path of Object.keys(a2.network)) delete a2.network[path];
  const c2 = worker({ ...release(3), stores: full, network: online(3) });
  assert.equal(await update(a2, c2), a2, "no room for C next to A");
  assert.equal(await (await a2.navigate("/sessions"))!.text(), shell(1));
  assert.deepEqual([...full.keys()], [a2.cacheName]);
});

test("an install deletes no cache it did not make: a release before with no mark of any kind still opens offline", async () => {
  const stores = new Map<string, FakeCache>();
  const a = await releaseA(stores);
  assert.equal(await (await a.cache()).match(INSTALLING), undefined, "A's cache bears no mark");
  // Another cache of this line that looks part way (a shell, nothing else), with no mark either.
  const partial = new FakeCache();
  await partial.put("/", new Response(SHELL_B, { headers: HTML }));
  stores.set(`${CACHE}-x`, partial);
  // B's very first request fails.
  const b = worker({ ...RELEASE_B, stores });
  assert.equal(await update(a, b), a);
  assert.deepEqual([...stores.keys()].sort(), [RELEASE_A_CACHE, `${CACHE}-x`].sort(), "only B's own cache went");
  assert.equal(await (await a.navigate("/sessions"))!.text(), SHELL);
  assert.equal(await (await a.get("/assets/app-1.js"))!.text(), APP);
  assert.equal(await (await a.get("/assets/vendor-1.js"))!.text(), VENDOR);
});

test("a navigation of the worker before, held while the next one installs, deletes nothing of it: the next one then takes over offline", async () => {
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  // A's cache short of its vendor chunk: its navigation has something to repair.
  await stores.get(RELEASE_A_CACHE)!.delete("/assets/vendor-1.js", { ignoreVary: true });
  // A again, as the browser starts it afresh to answer a navigation, its answer still on its way.
  let release!: () => void;
  const held = new Promise<void>((done) => (release = done));
  const a = worker({
    ...RELEASE_A,
    stores,
    network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [VENDOR, JS] },
    hold: (path) => (path === "/sessions" ? held : undefined),
  });
  const navigation = a.navigate("/sessions");
  const b = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
  await b.install();
  release();
  assert.equal(await (await navigation)!.text(), SHELL);
  assert.ok(stores.has(b.cacheName), "B's cache is still there");
  assert.equal(await (await a.cache()).text("/assets/vendor-1.js"), VENDOR, "A repaired its own");
  // Then offline, B takes over.
  for (const path of Object.keys(b.network)) delete b.network[path];
  await b.activate();
  assert.deepEqual([...stores.keys()], [b.cacheName]);
  assert.equal(await (await b.navigate("/sessions"))!.text(), SHELL_B);
  assert.equal(await (await b.get("/assets/app-2.js"))!.text(), APP_B);
  assert.equal(await (await b.get("/assets/vendor-1.js"))!.text(), VENDOR);
});

test("activate lets go only of the caches there when its install began, and never of one an install was filling", async () => {
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  let release!: () => void;
  const held = new Promise<void>((done) => (release = done));
  let holding = false;
  const { b, online } = await installedB(stores, { hold: (path) => (holding && path === "/assets/app-2.js" ? held : undefined) });
  // C's install under way as B takes over: its cache made and marked.
  const c = await new FakeCache().installing();
  stores.set(`${CACHE}-c`, c);
  // B's entry chunk lost: its activate fetches it again, and is held there.
  await (await b.cache()).delete("/assets/app-2.js", { ignoreVary: true });
  online();
  holding = true;
  const activating = b.activate();
  for (let i = 0; b.fetched.filter((f) => f === "/assets/app-2.js").length < 2; i++) {
    if (i > 10_000) assert.fail("activate never fetched the entry chunk again");
    await new Promise((done) => setImmediate(done));
  }
  // Meanwhile C's install finishes, and another cache is made.
  await c.delete(INSTALLING);
  stores.set(`${CACHE}-d`, new FakeCache());
  release();
  await activating;
  assert.equal(stores.has(RELEASE_A_CACHE), false, "what was there before: gone, B's cache whole");
  assert.ok(stores.has(`${CACHE}-c`), "the one an install was filling: kept, finished since");
  assert.ok(stores.has(`${CACHE}-d`), "one made since activate began: kept");
  assert.equal(await (await b.cache()).text("/assets/app-2.js"), APP_B);
});

test("an asset asked for at run time is served only as a complete 200 of the listed bytes: a 203 or a 206 is refused, a 404 passes", async () => {
  for (const status of [203, 206]) {
    const sw = worker({ network: { "/assets/app-1.js": [APP, JS, { status }] } });
    const res = (await sw.get("/assets/app-1.js"))!;
    assert.equal(res.status, 502, `${status}: refused`);
    assert.deepEqual(sw.fetched, ["/assets/app-1.js", "/assets/app-1.js (reload)"], `${status}: asked once more`);
    assert.equal(await (await sw.cache()).match("/assets/app-1.js", { ignoreVary: true }), undefined, `${status}: not kept`);
  }
  // A partial answer first, then the whole asset: that one, kept.
  let asked = 0;
  let twice: ReturnType<typeof worker>;
  twice = worker({
    network: { "/assets/app-1.js": [APP, JS, { status: 206 }] },
    onFetch: () => {
      if (++asked === 2) twice.network["/assets/app-1.js"] = [APP, JS];
    },
  });
  const res = (await twice.get("/assets/app-1.js"))!;
  assert.equal(res.status, 200);
  assert.equal(await res.text(), APP);
  assert.equal(await (await twice.cache()).text("/assets/app-1.js"), APP);
  // No asset there at all: as it is, never kept.
  const gone = worker({ network: { "/assets/app-1.js": 404 } });
  const missing = (await gone.get("/assets/app-1.js"))!;
  assert.equal(missing.status, 404);
  assert.equal(await (await gone.cache()).match("/assets/app-1.js", { ignoreVary: true }), undefined);
});

/** A copy kept with a `Vary: Accept`, and a request asking with `accept`. */
const varied = (body: string) => new Response(body, { headers: { ...JS, vary: "Accept" } });
const asking = (path: string, accept: string) => new Request(`${ORIGIN}${path}`, { headers: { accept } });

/** Release A's worker, installed and in charge, then offline; `stores` given when the test needs its hooks. */
async function offlineA(stores: Map<string, FakeCache> = new Map()) {
  const sw = worker({ ...RELEASE_A, stores, network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
  await sw.install();
  await sw.activate();
  for (const path of Object.keys(sw.network)) delete sw.network[path];
  return sw;
}

test("of a URL's copies kept one per Vary, the good one is found and kept alone: a bad one beside it never costs it", async () => {
  for (const engine of ["standard", "webkit", "chromium"] as const) {
    await copiesKeptOtherwise(engine);
  }
});

/** Release A offline, its two boot chunks each kept twice by a page — a bad copy under one Accept, then a good one under another — on `engine`. */
async function copiesKeptOtherwise(engine: Engine) {
  const stores = new Storage();
  stores.engine = engine;
  const sw = await offlineA(stores);
  const cache = await sw.cache();
  // In place of the worker's copy: a bad copy kept first, for one Accept; the good one after it, for another.
  for (const [path, body] of [
    ["/assets/app-1.js", APP],
    ["/assets/vendor-1.js", VENDOR],
  ] as const) {
    await cache.delete(path, { ignoreVary: true });
    await cache.put(asking(path, "text/html"), varied(EVIL));
    await cache.put(asking(path, "*/*"), varied(body));
    // Chromium keeps the last alone; the others keep both.
    assert.equal((await cache.matchAll(path, { ignoreVary: true })).length, engine === "chromium" ? 1 : 2, `${engine} ${path}`);
  }
  for (const [path, body, accept] of [
    ["/assets/app-1.js", APP, "text/html"],
    ["/assets/vendor-1.js", VENDOR, "*/*"],
  ] as const) {
    const res = (await sw.request(asking(path, accept)))!;
    assert.equal(res.status, 200, `${engine} ${path}`);
    assert.equal(await res.text(), body, `${engine} ${path}`);
    const kept = await cache.matchAll(path, { ignoreVary: true });
    assert.equal(kept.length, 1, `${engine} ${path}: kept alone`);
    assert.ok(ownForm(kept[0]!), `${engine} ${path}`);
    assert.equal(await kept[0]!.text(), body, `${engine} ${path}`);
  }
}

test("two reads of an asset whose copies are all bad: the one that looked first never deletes the good copy the other kept since", async () => {
  for (const engine of ["standard", "webkit", "chromium"] as const) {
    const stores = new Storage();
    stores.engine = engine;
    const sw = await offlineA(stores);
    const cache = await sw.cache();
    const path = "/assets/app-1.js";
    // In place of the worker's copy: one bad copy, kept for another Accept.
    await cache.delete(path, { ignoreVary: true });
    await cache.put(asking(path, "text/html"), varied(EVIL));
    // The first read is held once it has the copies there.
    let release!: () => void;
    const held = new Promise<void>((done) => (release = done));
    let looked!: () => void;
    const seen = new Promise<void>((done) => (looked = done));
    const matchAll = cache.matchAll.bind(cache);
    let first = true;
    cache.matchAll = async (req, opts) => {
      const copies = await matchAll(req, opts);
      if (first && new URL(typeof req === "string" ? req : req.url, ORIGIN).pathname === path) {
        first = false;
        looked();
        await held;
      }
      return copies;
    };
    const slow = sw.request(asking(path, "*/*"));
    await seen;
    // The second, meanwhile: the bad copy goes, and the asset comes from the network and is kept.
    sw.network[path] = [APP, JS];
    assert.equal(await (await sw.request(asking(path, "*/*")))!.text(), APP, engine);
    delete sw.network[path];
    // Offline, the first goes on.
    release();
    assert.equal(await (await slow)!.text(), APP, `${engine}: the first finds the good copy kept since`);
    assert.equal(await (await sw.get(path))!.text(), APP, `${engine}: and it is there for the next, offline`);
    const kept = await cache.matchAll(path, { ignoreVary: true });
    assert.equal(kept.length, 1, `${engine}: kept alone`);
    assert.ok(ownForm(kept[0]!), engine);
  }
});

test("with no room left, a good copy that cannot be kept again is still served and stays where it was, and a fetched one is served", async () => {
  const stores = new Storage();
  const sw = await offlineA(stores);
  const cache = await sw.cache();
  // In place of the worker's copy: a good one kept otherwise.
  await cache.delete("/assets/app-1.js", { ignoreVary: true });
  await cache.put(asking("/assets/app-1.js", "text/html"), varied(APP));
  stores.full = true;
  const res = (await sw.request(asking("/assets/app-1.js", "*/*")))!;
  assert.equal(res.status, 200);
  assert.equal(await res.text(), APP);
  const kept = await cache.matchAll("/assets/app-1.js", { ignoreVary: true });
  assert.equal(kept.length, 1, "the copy it had is there still");
  assert.equal(await kept[0]!.text(), APP);
  // One that comes from the network: served, and not kept.
  stores.full = false;
  await cache.delete("/assets/vendor-1.js", { ignoreVary: true });
  stores.full = true;
  sw.network["/assets/vendor-1.js"] = [VENDOR, JS];
  const fetched = (await sw.get("/assets/vendor-1.js"))!;
  assert.equal(await fetched.text(), VENDOR);
  assert.equal(await cache.match("/assets/vendor-1.js", { ignoreVary: true }), undefined);
});

test("an earlier cache's good copy behind a bad one of another Vary is still taken by the install and carried by activate", async () => {
  const LAZY = "export const lazy = 1;";
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  const a = stores.get(RELEASE_A_CACHE)!;
  for (const [path, body] of [
    ["/assets/vendor-1.js", VENDOR],
    ["/assets/lazy-1.js", LAZY],
  ] as const) {
    // These two alone, the bad one first: no copy of the worker's ahead of them.
    await a.delete(path, { ignoreVary: true });
    await a.put(asking(path, "text/html"), varied(EVIL));
    await a.put(asking(path, "*/*"), varied(body));
    assert.deepEqual(await Promise.all((await a.matchAll(path, { ignoreVary: true })).map((res) => res.text())), [EVIL, body], path);
  }
  // Neither is on the network: A's cache alone has them.
  const { b } = await installedB(stores, { table: { ...RELEASE_B.table, "/assets/lazy-1.js": sha(LAZY) } });
  assert.equal(b.skipped, true);
  assert.deepEqual(b.fetched.filter((f) => f.includes("vendor-1") || f.includes("lazy-1")), [], "asked of the network: neither");
  assert.equal(await (await b.cache()).text("/assets/vendor-1.js"), VENDOR);
  await b.activate();
  assert.deepEqual([...stores.keys()], [b.cacheName]);
  assert.equal(await (await b.cache()).text("/assets/lazy-1.js"), LAZY, "the lazy chunk carried");
  assert.equal(await (await b.get("/assets/vendor-1.js"))!.text(), VENDOR);
});

test("activate lets go of no cache made since its install began: one whose install ends as it is looked at, or another line's being filled", async () => {
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  const { b, online } = await installedB(stores);
  online();
  // C's install, under way since B's was done: it ends, its mark taken off, the moment anyone looks.
  const c = await new FakeCache().installing();
  const match = c.match.bind(c);
  c.match = async (req, opts) => {
    if (new URL(typeof req === "string" ? req : req.url, ORIGIN).pathname === INSTALLING) await c.delete(INSTALLING);
    return match(req, opts);
  };
  stores.set(`${CACHE}-c`, c);
  // And the next line's, being filled.
  const NEXT = CACHE.replace(/\d+$/, (n) => String(Number(n) + 1));
  stores.set(`${NEXT}-d`, await new FakeCache().installing());
  await b.activate();
  assert.equal(stores.has(RELEASE_A_CACHE), false, "A's, there when B's install began: gone");
  assert.ok(stores.has(`${CACHE}-c`), "C's: kept");
  assert.ok(stores.has(`${NEXT}-d`), "the next line's: kept");
});

test("an install whose cache is deleted as it takes its mark off fails, rather than take over with an empty cache", async () => {
  const stores = new Storage();
  const a = await releaseA(stores);
  const b = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  stores.onDelete = (cache, path) => {
    if (path === INSTALLING && cache === stores.get(b.cacheName)) stores.delete(b.cacheName);
  };
  assert.equal(await update(a, b), a);
  assert.equal(b.skipped, false);
  assert.equal(stores.has(b.cacheName), false, "and leaves no cache");
  assert.equal(await (await a.navigate("/sessions"))!.text(), SHELL, "A is still in charge, and opens offline");
});

test("a build's cache there before its install is marked while it fills, kept unmarked when it fails, and left by an activate while marked", async () => {
  const stores = new Map<string, FakeCache>();
  const a = await releaseA(stores);
  // B's cache as an earlier install of B left it: its shell and vendor chunk, unmarked.
  const kept = new FakeCache();
  await kept.put("/", new Response(SHELL_B, { headers: HTML }));
  await kept.put("/assets/vendor-1.js", new Response(VENDOR, { headers: JS }));
  stores.set(`${CACHE}-${RELEASE_B.build}`, kept);
  let marked: boolean | undefined;
  const b = worker({
    ...RELEASE_B,
    stores,
    network: { "/sessions": [SHELL_B, HTML] },
    onFetch: (path) => {
      if (path === "/assets/app-2.js") marked = kept.entries.has(new URL(INSTALLING, ORIGIN).href);
    },
  });
  assert.equal(await update(a, b), a);
  assert.equal(marked, true, "marked while it filled");
  assert.equal(stores.get(b.cacheName), kept, "kept");
  assert.equal(await kept.match(INSTALLING), undefined, "its mark taken off");
  assert.equal(await kept.text("/assets/vendor-1.js"), VENDOR);

  // B installed, then A's build taken up by an install again before B's activate: A's cache is left.
  b.network["/assets/app-2.js"] = [APP_B, JS];
  await b.install();
  await stores.get(RELEASE_A_CACHE)!.installing();
  await b.activate();
  assert.ok(stores.has(RELEASE_A_CACHE), "marked as B's activate came to it: left");
});

test("a cache its build's install fills again while the next build's activate is under way is left by it: that build then opens offline", async () => {
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  let release!: () => void;
  const held = new Promise<void>((done) => (release = done));
  let holding = false;
  const { b, online } = await installedB(stores, { hold: (path) => (holding && path === "/assets/app-2.js" ? held : undefined) });
  // B's entry chunk lost: its activate fetches it again, and is held there.
  await (await b.cache()).delete("/assets/app-2.js", { ignoreVary: true });
  online();
  holding = true;
  const activating = b.activate();
  for (let i = 0; b.fetched.filter((f) => f === "/assets/app-2.js").length < 2; i++) {
    if (i > 10_000) assert.fail("activate never fetched the entry chunk again");
    await new Promise((done) => setImmediate(done));
  }
  // Meanwhile the site goes back to A: A's worker again, its install run to the end in A's own cache.
  const again = worker({ ...RELEASE_A, stores, network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
  await again.install();
  assert.equal(again.skipped, true, "A's install done: it asks to take over");
  release();
  await activating;
  assert.ok(stores.has(RELEASE_A_CACHE), "B's activate left A's cache: filled again since B's install noted it");
  // Then A takes over, offline.
  for (const path of Object.keys(again.network)) delete again.network[path];
  for (const path of Object.keys(b.network)) delete b.network[path];
  await again.activate();
  assert.equal(await (await again.navigate("/sessions"))!.text(), SHELL, "A opens offline");
  assert.equal(await (await again.get("/assets/app-1.js"))!.text(), APP, "with its entry chunk");
  assert.deepEqual([...stores.keys()], [RELEASE_A_CACHE], "and B's cache goes at A's activate");
});

test("a noted cache whose note cannot be read at activate's last look is left: its build, installed again meanwhile, then opens offline", async () => {
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  const cache = stores.get(RELEASE_A_CACHE)!;
  // A's cache with no note (as an older worker left it): B's install notes it as filled by none.
  await cache.delete(BEFORE);
  const { b } = await installedB(stores);
  const again = worker({ ...RELEASE_A, stores, network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
  // B's activate reads A's note twice: A's install runs to the end right after the first read, and the second fails.
  let reads = 0;
  const match = cache.match.bind(cache);
  cache.match = async (req, opts) => {
    if (new URL(typeof req === "string" ? req : req.url, ORIGIN).pathname !== BEFORE) return match(req, opts);
    if (++reads === 2) throw new DOMException("the note cannot be read", "UnknownError");
    const note = await match(req, opts);
    if (reads === 1) await again.install();
    return note;
  };
  await b.activate();
  assert.equal(reads, 2, "B's activate read A's note before carrying from it, and again after");
  assert.equal(again.skipped, true, "A's install done");
  assert.ok(stores.has(RELEASE_A_CACHE), "A's cache: left, its note not to be read at the last look");
  // Then A takes over, offline.
  for (const path of Object.keys(again.network)) delete again.network[path];
  await again.activate();
  assert.equal(await (await again.navigate("/sessions"))!.text(), SHELL, "A opens offline");
  assert.equal(await (await again.get("/assets/app-1.js"))!.text(), APP, "with its entry chunk");
});

test("an install that fails in a cache of its build there before keeps that cache: its mark goes, no note of it is left, and what it wrote stays", async () => {
  // A hub's B shell: what the install keeps before it fails for want of the entry chunk.
  const hubB = SHELL_B.replace("<head>", '<head><meta name="droppen-hub" content="wss://droppen.test" />');
  const cases: [string, Record<string, Answer>, string][] = [
    ["its very first request failing", {}, SHELL_B],
    ["a hub's shell kept, the entry chunk not to be had", { "/sessions": [hubB, HTML] }, hubB],
  ];
  for (const [what, network, shell] of cases) {
    const stores = new Map<string, FakeCache>();
    const a = await releaseA(stores);
    // B's cache as an earlier install of B left it: a local server's shell and the vendor chunk, unmarked.
    const kept = new FakeCache();
    await kept.put("/", new Response(SHELL_B, { headers: HTML }));
    await kept.put("/assets/vendor-1.js", new Response(VENDOR, { headers: JS }));
    stores.set(`${CACHE}-${RELEASE_B.build}`, kept);
    const before = await kept.paths();
    const b = worker({ ...RELEASE_B, stores, network });
    assert.equal(await update(a, b), a, what);
    assert.equal(stores.get(b.cacheName), kept, `${what}: kept`);
    assert.deepEqual(await kept.paths(), before, `${what}: the same entries, with no mark or note`);
    assert.equal(await kept.text("/"), shell, `${what}: the shell as the install left it, not put back`);
    assert.equal(await kept.text("/assets/vendor-1.js"), VENDOR, what);
  }
});

test("an install that fails after writing its note, in a cache of its build there before, keeps that cache with its note: an activate that noted it earlier leaves it, a later one lets it go", async () => {
  const stores = new Storage();
  await releaseA(stores);
  // B's cache as an install of B left it.
  await installedB(stores);
  const filledBy = async () => (await (await stores.get(`${CACHE}-${RELEASE_B.build}`)!.match(BEFORE))!.json()).install as string;
  const first = await filledBy();
  const online = (): Record<string, Answer> => ({ "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] });
  // C, the next build (B's files, under another id), installed, noting B's cache as it is.
  const c = worker({ ...RELEASE_B, build: "c", stores, network: online() });
  await c.install();
  // B's install again: its note written, then its entry chunk lost as its mark comes off.
  const b = worker({ ...RELEASE_B, stores, network: online() });
  stores.onDelete = (cache, path) => {
    if (path === INSTALLING && cache === stores.get(b.cacheName)) void cache.delete("/assets/app-2.js", { ignoreVary: true });
  };
  await assert.rejects(b.install(), /lost/);
  stores.onDelete = undefined;
  const kept = stores.get(b.cacheName);
  assert.ok(kept, "B's cache: kept");
  assert.equal(await kept.match(INSTALLING), undefined, "unmarked");
  assert.notEqual(await filledBy(), first, "with the note this install wrote");
  // C takes over, offline: B's cache, filled since C noted it, stays for now, and C opens as it should.
  for (const path of Object.keys(c.network)) delete c.network[path];
  await c.activate();
  assert.ok(stores.has(b.cacheName), "left by C's activate");
  assert.equal(await (await c.navigate("/sessions"))!.text(), SHELL_B, "C opens offline");
  assert.equal(await (await c.get("/assets/app-2.js"))!.text(), APP_B);
  // The next build's activate lets it go.
  const d = worker({ ...RELEASE_B, build: "d", stores, network: online() });
  await d.install();
  await d.activate();
  assert.deepEqual([...stores.keys()], [d.cacheName], "B's and C's caches go then");
});

test("an install that cannot so much as mark its cache leaves no cache behind, nor does a retry, nor one that finds its cache empty", async () => {
  const stores = new Storage();
  const a = await releaseA(stores);
  // No room for even the mark.
  stores.full = true;
  const b = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS] } });
  assert.equal(await update(a, b), a);
  assert.equal(stores.has(b.cacheName), false, "no room: no cache left");
  // Room again, cut off part way: the cache it made is still its own to delete.
  stores.full = false;
  const again = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML] } });
  assert.equal(await update(a, again), a);
  assert.equal(stores.has(again.cacheName), false, "the retry's partial cache: gone");
  // An empty cache of this build (a worker stopped between making its cache and marking it): this install's own.
  stores.set(b.cacheName, new FakeCache(stores));
  const third = worker({ ...RELEASE_B, stores, network: { "/sessions": [SHELL_B, HTML] } });
  assert.equal(await update(a, third), a);
  assert.equal(stores.has(third.cacheName), false, "the empty one it took as its own: gone");
  assert.equal(await (await a.navigate("/sessions"))!.text(), SHELL);
});

test("a navigation makes this build's cache whole for the languages it shows, as activate wants them", async () => {
  const LANG = "export default { hello: 'konnichiwa' };";
  const stores = new Map<string, FakeCache>();
  const a = await releaseA(stores);
  const { b, online } = await installedB(stores, {
    languages: { ja: { prefix: "/assets/lang-ja-", files: ["/assets/lang-ja-2.js"] } },
    navigator: { languages: ["ja"] },
    table: { ...RELEASE_B.table, "/assets/lang-ja-2.js": sha(LANG) },
    network: { "/sessions": [SHELL_B, HTML], "/assets/app-2.js": [APP_B, JS], "/assets/lang-ja-2.js": [LANG, JS] },
  });
  assert.equal(await (await b.cache()).text("/assets/lang-ja-2.js"), LANG, "precached");
  await (await b.cache()).delete("/assets/lang-ja-2.js", { ignoreVary: true });
  await b.activate();
  assert.ok(stores.has(RELEASE_A_CACHE), "offline, short of it: A's cache is kept");
  online();
  await b.navigate("/sessions");
  assert.equal(await (await b.cache()).text("/assets/lang-ja-2.js"), LANG, "made whole by the navigation");
  assert.ok(stores.has(RELEASE_A_CACHE), "deleting nothing");
  assert.equal(await (await a.cache()).text("/"), SHELL);
  for (const path of Object.keys(b.network)) delete b.network[path];
  assert.equal(await (await b.get("/assets/lang-ja-2.js"))!.text(), LANG);
});

test("a navigation that brings this build's shell in the other mode makes the cache whole for that mode, though it was whole for the first", async () => {
  const CLOUD = "export const cloud = 2;";
  const markedB = SHELL_B.replace("<head>", '<head><meta name="droppen-hub" content="wss://droppen.test" />');
  const stores = new Map<string, FakeCache>();
  await releaseA(stores);
  const { b, online } = await installedB(stores, { precacheCloud: ["/assets/cloud-2.js"], table: { ...RELEASE_B.table, "/assets/cloud-2.js": sha(CLOUD) } });
  online();
  await b.activate();
  assert.deepEqual([...stores.keys()], [b.cacheName], "whole for the local shell");
  assert.equal(await (await b.cache()).match("/assets/cloud-2.js", { ignoreVary: true }), undefined, "no cloud chunk for a local page");
  // The same build, now served by a hub.
  b.network["/sessions"] = [markedB, HTML];
  b.network["/assets/cloud-2.js"] = [CLOUD, JS];
  await b.navigate("/sessions");
  assert.equal(await (await b.cache()).text("/"), markedB);
  assert.equal(await (await b.cache()).text("/assets/cloud-2.js"), CLOUD, "the hub's page boots from the cloud chunk: kept now");
  for (const path of Object.keys(b.network)) delete b.network[path];
  assert.equal(await (await b.navigate("/sessions"))!.text(), markedB);
  assert.equal(await (await b.get("/assets/cloud-2.js"))!.text(), CLOUD);
});

test("a good copy kept with a Vary is found whatever a request asks, and kept again as the worker keeps it", async () => {
  const sw = worker({ ...RELEASE_A, network: { "/sessions": [SHELL, HTML], "/assets/app-1.js": [APP, JS], "/assets/vendor-1.js": [VENDOR, JS] } });
  // Before the install: this build's bytes in its own cache, kept under a request asking for HTML, with a Vary on it.
  const askingHtml = (path: string) => asking(path, "text/html");
  await (await sw.cache()).put(askingHtml("/assets/vendor-1.js"), varied(VENDOR));
  await sw.install();
  assert.equal(sw.fetched.includes("/assets/vendor-1.js"), false, "the install took it as it was");
  await sw.activate();
  for (const path of Object.keys(sw.network)) delete sw.network[path];
  // After: a page writes one the same way.
  const cache = await sw.cache();
  await cache.delete("/assets/app-1.js", { ignoreVary: true });
  await cache.put(askingHtml("/assets/app-1.js"), varied(APP));
  const asScript = (path: string) => new Request(`${ORIGIN}${path}`, { headers: { accept: "*/*" } });
  assert.equal(await cache.match(asScript("/assets/app-1.js")), undefined, "a lookup that minds the Vary misses it");
  // Offline, the module loader asks with its own Accept.
  for (const path of ["/assets/app-1.js", "/assets/vendor-1.js"]) {
    const res = (await sw.request(asScript(path)))!;
    assert.equal(res.status, 200, path);
    const kept = await cache.matchAll(path, { ignoreVary: true });
    assert.equal(kept.length, 1, `${path}: kept again, alone`);
    assert.ok(ownForm(kept[0]!), path);
  }
  assert.equal(await (await sw.request(asScript("/assets/app-1.js")))!.text(), APP);
});

test("the offline shell: kept and served only when it is this build's, this origin's hub's marker aside", async () => {
  // Online: served as it came, and kept only if it is this build's.
  const sw = worker({ network: { "/sessions": [marked(), HTML] } });
  assert.equal(await (await sw.navigate("/sessions"))!.text(), marked());
  assert.equal(await (await sw.cache()).text("/"), marked(), "with the marker: kept");
  delete sw.network["/sessions"];
  assert.equal(await (await sw.navigate("/sessions"))!.text(), marked(), "offline: the kept shell");

  // Another build's shell (a newer release while this worker is the older one): served online, never kept.
  const newer = worker({ network: { "/signin": [SHELL.replace("app-1", "app-2"), HTML] } });
  assert.match(await (await newer.navigate("/signin"))!.text(), /app-2/);
  assert.equal(await (await newer.cache()).match("/"), undefined);

  // A marker that is not exactly the hub's, or not where it writes it, is part of the shell.
  for (const odd of [SHELL.replace("<head>", '<head><meta name="droppen-hub" content="javascript:x" />'), SHELL.replace("</head>", '<meta name="droppen-hub" content="wss://x" /></head>')]) {
    const sw2 = worker({ network: { "/": [odd, HTML] } });
    await sw2.navigate("/");
    assert.equal(await (await sw2.cache()).match("/"), undefined, odd);
  }

  // A tampered shell in the cache is not served offline, and goes.
  const offline = worker();
  await (await offline.cache()).put("/", new Response(SHELL.replace("</body>", "<script>evil()</script></body>"), { headers: HTML }));
  await assert.rejects(offline.navigate("/sessions"));
  assert.equal(await (await offline.cache()).match("/"), undefined);
});

test("the old marker's name is read for one release: the shell is still this build's", async () => {
  const sw = worker({ network: { "/sessions": [legacyMarked(), HTML] } });
  assert.equal(await (await sw.navigate("/sessions"))!.text(), legacyMarked());
  assert.equal(await (await sw.cache()).text("/"), legacyMarked(), "kept as this build's with the old marker");
});

test("a shell pointed at any hub but this origin's own is never kept, served or left in the cache", async () => {
  const own = '<meta name="droppen-hub" content="wss://droppen.test" />';
  const foreign = [
    ["another hub", marked("wss://evil.example")],
    ["ws:// on an https origin", marked("ws://droppen.test")],
    ["another port", marked("wss://droppen.test:8443")],
    ["a second marker", SHELL.replace("<head>", `<head>${own}<meta name="droppen-hub" content="wss://evil.example" />`)],
    ["the marker twice", SHELL.replace("<head>", `<head>${own}${own}`)],
    ["the marker elsewhere", SHELL.replace("</head>", `${own}</head>`)],
  ];
  for (const [what, shell] of foreign) {
    // Online: served as it came (the page is the network's), never kept.
    const sw = worker({ network: { "/sessions": [shell, HTML] } });
    assert.equal(await (await sw.navigate("/sessions"))!.text(), shell, what);
    assert.equal(await (await sw.cache()).match("/"), undefined, `${what}: not kept`);
    // Written into the cache by a page: not served offline, and gone.
    const offline = worker();
    await (await offline.cache()).put("/", new Response(shell, { headers: HTML }));
    await assert.rejects(offline.navigate("/sessions"), `${what}: not served`);
    assert.equal(await (await offline.cache()).match("/"), undefined, `${what}: dropped`);
    // And on activate.
    const later = worker();
    await (await later.cache()).put("/", new Response(shell, { headers: HTML }));
    await later.activate();
    assert.equal(await (await later.cache()).match("/"), undefined, `${what}: dropped on activate`);
  }
});

test("every build keeps a shell marked with this origin's own hub or droppen.app's canonical one, and no other", async () => {
  const api = "wss://api.droppen.app";
  assert.match(SOURCE, /^const CANONICAL_HUB = "wss:\/\/api\.droppen\.app";$/m, "named by the worker's own source");
  // The worker as every droppen.app build ships it: no hub filled in.
  for (const [what, shell] of [
    ["the canonical hub (a cloud build's shell, my. and www.)", marked(api)],
    ["the canonical hub, by the old marker's name", legacyMarked(api)],
    ["this origin's own hub", marked()],
  ]) {
    const sw = worker({ network: { "/sessions": [shell, HTML] } });
    assert.equal(await (await sw.navigate("/sessions"))!.text(), shell, what);
    assert.equal(await (await sw.cache()).text("/"), shell, `${what}: kept`);
    delete sw.network["/sessions"];
    assert.equal(await (await sw.navigate("/sessions"))!.text(), shell, `${what}: served offline`);
    // And kept through activate, where every cached shell is checked again.
    const later = worker();
    await (await later.cache()).put("/", new Response(shell, { headers: HTML }));
    await later.activate();
    assert.equal(await (await later.cache()).text("/"), shell, `${what}: kept on activate`);
  }
  for (const [what, shell] of [
    ["another hub", marked("wss://evil.example")],
    ["the canonical hub over ws://", marked("ws://api.droppen.app")],
    ["a look-alike of the canonical hub", marked("wss://api.droppen.app.evil.example")],
    ["the canonical hub and this origin's", SHELL.replace("<head>", `<head><meta name="droppen-hub" content="${api}" /><meta name="droppen-hub" content="wss://droppen.test" />`)],
  ]) {
    const sw = worker({ network: { "/sessions": [shell, HTML] } });
    await sw.navigate("/sessions");
    assert.equal(await (await sw.cache()).match("/"), undefined, `${what}: not kept`);
    const offline = worker();
    await (await offline.cache()).put("/", new Response(shell, { headers: HTML }));
    await assert.rejects(offline.navigate("/sessions"), `${what}: not served`);
    assert.equal(await (await offline.cache()).match("/"), undefined, `${what}: dropped`);
  }
});

test("a cloud build for another hub (`DROPPEN_WEB_HUB_ORIGIN`) keeps that hub's shell too, and still no other", async () => {
  const other = "wss://hub.example";
  for (const origin of [other, "wss://api.droppen.app", "wss://droppen.test"]) {
    const sw = worker({ hub: other, network: { "/sessions": [marked(origin), HTML] } });
    await sw.navigate("/sessions");
    assert.equal(await (await sw.cache()).text("/"), marked(origin), `${origin}: kept`);
  }
  const foreign = worker({ hub: other, network: { "/sessions": [marked("wss://evil.example"), HTML] } });
  await foreign.navigate("/sessions");
  assert.equal(await (await foreign.cache()).match("/"), undefined);
  // Without it, that hub is another hub like any.
  const plain = worker({ network: { "/sessions": [marked(other), HTML] } });
  await plain.navigate("/sessions");
  assert.equal(await (await plain.cache()).match("/"), undefined);
});

test("the offline shell is served with the worker's own headers, never the cached ones", async () => {
  const scripts = ["'sha256-boot'"];
  const sw = worker({ scripts });
  // A page wrote this build's shell with a permissive policy of its own.
  await (await sw.cache()).put(
    "/",
    new Response(marked(), { headers: { "content-type": "text/html", "content-security-policy": "script-src * 'unsafe-inline'", "x-from-the-page": "1" } }),
  );
  const res = (await sw.navigate("/sessions"))!;
  assert.equal(await res.text(), marked());
  assert.equal(res.headers.get("x-from-the-page"), null);
  assert.equal(res.headers.get("content-type"), "text/html; charset=utf-8");
  assert.equal(res.headers.get("x-content-type-options"), "nosniff");
  assert.equal(res.headers.get("referrer-policy"), "no-referrer");
  assert.equal(res.headers.get("permissions-policy"), "publickey-credentials-get=(self), publickey-credentials-create=(self)");
  assert.equal(
    res.headers.get("content-security-policy"),
    "default-src 'self'; script-src 'self' 'sha256-boot'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; " +
      "connect-src 'self' wss://droppen.test https: wss:; worker-src 'self' blob:; manifest-src 'self'; frame-src 'self'; frame-ancestors 'none'; " +
      "base-uri 'self'; form-action 'self'; object-src 'none'",
  );
  // A local server's shell (no marker): the same policy on its own origin, framed by itself as that server allows.
  const local = worker({ scripts });
  await (await local.cache()).put("/", new Response(SHELL, { headers: { "content-security-policy": "frame-ancestors *" } }));
  const policy = (await local.navigate("/sessions"))!.headers.get("content-security-policy")!;
  assert.match(policy, /script-src 'self' 'sha256-boot';/);
  assert.match(policy, /connect-src 'self' wss:\/\/droppen\.test;/);
  assert.match(policy, /frame-ancestors 'self'/);
});

test("a tapped notification leads only to a path of this origin, focused or opened", async () => {
  const cases: [unknown, string][] = [
    ["/sessions/claude/abc?x=1#end", "/sessions/claude/abc?x=1#end"],
    ["https://evil.example/x", "/sessions"],
    ["//evil.example/x", "/sessions"],
    ["/\\evil.example/x", "/sessions"],
    ["/\t/evil.example/x", "/sessions"],
    ["javascript:alert(1)", "/sessions"],
    [42, "/sessions"],
    [undefined, "/sessions"],
  ];
  for (const [url, to] of cases) {
    const sw = worker();
    await sw.tap(url);
    assert.deepEqual(sw.opened, [to], `openWindow for ${String(url)}`);
    const open = worker();
    open.windows.push({ focus: async () => undefined, postMessage: (m) => void open.posted.push(m) });
    await open.tap(url);
    assert.deepEqual(open.posted, [{ type: "nav", url: to }], `postMessage for ${String(url)}`);
    assert.deepEqual(open.opened, []);
  }
});

test("a notice about a scheduled task opens the scheduled tasks, not the first settings section", async () => {
  const TASKS = "/settings?section=scheduled%20tasks";
  const cases: [string, string | undefined, string][] = [
    ["/settings", "schedule/sched-1", TASKS],
    ["/settings?section=about", "schedule/sched-1", "/settings?section=about"],
    ["/sessions/claude/abc", "schedule/sched-1", "/sessions/claude/abc"],
    ["/settings", "quota", "/settings"],
    ["/settings", undefined, "/settings"],
  ];
  for (const [url, tag, to] of cases) {
    const sw = worker();
    await sw.tap(url, tag);
    assert.deepEqual(sw.opened, [to], `openWindow for ${url} tagged ${tag}`);
    const open = worker();
    open.windows.push({ focus: async () => undefined, postMessage: (m) => void open.posted.push(m) });
    await open.tap(url, tag);
    assert.deepEqual(open.posted, [{ type: "nav", url: to }], `postMessage for ${url} tagged ${tag}`);
  }
});

test("the build writes every asset's sha256 and the shell's into sw.js, sorted, and fails without the markers", () => {
  const dir = mkdtempSync(join(tmpdir(), "sw-integrity-"));
  try {
    mkdirSync(join(dir, "assets", "fonts"), { recursive: true });
    writeFileSync(join(dir, "index.html"), BUILT);
    writeFileSync(join(dir, "assets", "vendor-1.js"), VENDOR);
    writeFileSync(join(dir, "assets", "app-1.js"), APP);
    writeFileSync(join(dir, "assets", "fonts", "a.woff2"), "font$&$'");
    writeFileSync(join(dir, "sw.js"), SOURCE);
    fillServiceWorker(dir, ["/assets/app-1.js"], { cloudBoot: ["/assets/vendor-1.js"] });
    let text = readFileSync(join(dir, "sw.js"), "utf8");
    assert.match(text, /^const HUB_ORIGIN = "";$/m, "a normal build: only this origin's own marker is accepted");
    assert.match(text, /^const PRECACHE = \["\/assets\/app-1\.js"\];$/m);
    assert.match(text, /^const PRECACHE_CLOUD = \["\/assets\/vendor-1\.js"\];$/m);
    const table = JSON.parse(/^const INTEGRITY = (\{.*\});$/m.exec(text)![1]!);
    assert.deepEqual(Object.keys(table), ["/assets/app-1.js", "/assets/fonts/a.woff2", "/assets/vendor-1.js"]);
    assert.equal(table["/assets/fonts/a.woff2"], sha("font$&$'"));
    assert.match(text, new RegExp(`^const SHELL_SHA256 = "${sha(BUILT)}";$`, "m"));
    // The inline boot script's CSP source, as a hub allows it; the module script (src=) is none.
    const sources = JSON.parse(/^const SHELL_SCRIPTS = (\[.*\]);$/m.exec(text)![1]!);
    assert.deepEqual(sources, [`'sha256-${createHash("sha256").update(BOOT).digest("base64")}'`]);
    assert.deepEqual(inlineScriptSources(BUILT), sources);
    assert.match(text, /^const LANGUAGES = \{\};$/m, "no language chunks given: none");
    // Last, the build's id: the worker's own sha256 with everything else filled in.
    const build = /^const BUILD = "([0-9a-f]{16})";$/m.exec(text)![1]!;
    assert.equal(build, sha(text.replace(`const BUILD = "${build}";`, 'const BUILD = "";')).slice(0, 16));
    // Filled once: a second run finds no marker.
    assert.throws(() => fillServiceWorker(dir, []), /has no `const PRECACHE = \[\];` to fill in/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the build writes each language's translations into the worker, for it to precache the ones the browser shows", () => {
  const dir = mkdtempSync(join(tmpdir(), "sw-integrity-"));
  try {
    mkdirSync(join(dir, "assets"), { recursive: true });
    writeFileSync(join(dir, "index.html"), BUILT);
    writeFileSync(join(dir, "sw.js"), SOURCE);
    const languages = { ja: { prefix: "/assets/lang-ja-", files: ["/assets/lang-ja-2.js"] } };
    fillServiceWorker(dir, [], { languages });
    assert.deepEqual(JSON.parse(/^const LANGUAGES = (\{.*\});$/m.exec(readFileSync(join(dir, "sw.js"), "utf8"))![1]!), languages);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

/** `fillServiceWorker` run on a fresh build with `opts`: the `sw.js` it writes. */
function filled(opts: Parameters<typeof fillServiceWorker>[2], source = SOURCE): string {
  const dir = mkdtempSync(join(tmpdir(), "sw-integrity-"));
  try {
    mkdirSync(join(dir, "assets"), { recursive: true });
    writeFileSync(join(dir, "index.html"), BUILT);
    writeFileSync(join(dir, "assets", "app-1.js"), APP);
    writeFileSync(join(dir, "sw.js"), source);
    fillServiceWorker(dir, ["/assets/app-1.js"], opts);
    return readFileSync(join(dir, "sw.js"), "utf8");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("a cloud build for droppen.app's canonical hub writes the plain build's worker, byte for byte", () => {
  assert.equal(CANONICAL_HUB, "wss://api.droppen.app");
  assert.equal(CANONICAL_HUB, VERIFIER_CANONICAL_HUB, "the hub scripts/verify-web.mjs accepts for droppen.app's hosts");
  assert.equal(cloudConfig({ DROPPEN_WEB_MODE: "cloud" })?.hubOrigin, CANONICAL_HUB, "the cloud build's default marker");
  const plain = filled({});
  assert.equal(filled({ hubOrigin: CANONICAL_HUB }), plain);
  assert.match(plain, /^const HUB_ORIGIN = "";$/m);
});

test("a cloud build for another hub writes it into the worker, which accepts it too", () => {
  assert.match(filled({ hubOrigin: "wss://hub.example" }), /^const HUB_ORIGIN = "wss:\/\/hub\.example";$/m);
  assert.notEqual(filled({ hubOrigin: "wss://hub.example" }), filled({}), "that build's worker is not the attested one");
});

test("the build refuses a worker that does not name droppen.app's canonical hub as the build does", () => {
  for (const source of [SOURCE.replace(/^const CANONICAL_HUB = .*$/m, ""), SOURCE.replace('const CANONICAL_HUB = "wss://api.droppen.app";', 'const CANONICAL_HUB = "wss://hub.example";')]) {
    assert.throws(() => filled({}, source), /has no `const CANONICAL_HUB = "wss:\/\/api\.droppen\.app";`/);
  }
});
