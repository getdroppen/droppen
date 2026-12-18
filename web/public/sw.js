/* Droppen service worker (PWA). Deliberately conservative:
 *
 * - the live surfaces (`/api/**`, which carries the websockets too, the
 *   `/embed/**` app iframes, and `/plugins/**`, the instance's plugin code)
 *   NEVER enter the fetch handler — not calling respondWith leaves the
 *   browser's own networking untouched, which is the only safe thing to do
 *   with streaming and upgrade requests;
 * - SPA navigations are network-first: online you always get the server's
 *   current index.html (a stale shell against a fresh API is an outage), and
 *   offline you get the last cached shell instead of the browser error page;
 * - `/assets/**` is cache-first: vite writes a content hash into every one of
 *   those filenames, so they are immutable by construction;
 * - integrity: the build writes into INTEGRITY the sha256 of every file under
 *   /assets/, and into SHELL_SHA256 the shell's (web/build/service-worker.ts).
 *   They are the only thing this worker trusts — anything in Cache Storage may
 *   have been put there by a page (a page's scripts can write it) or by an
 *   earlier delivery — so an asset is cached only when its bytes have its
 *   listed sha256, and served from the cache only after they are hashed again
 *   and still do. A cached copy that does not is deleted and fetched again; a
 *   fetched one that does not is refused, never handed to the page. An asset
 *   this build does not list (a newer release's, while this worker is the
 *   older one) passes through from the network and is never cached. The
 *   offline shell is kept and served only when it is this build's with no
 *   `droppen-hub` marker (or its `rh-hub` predecessor), or with one alone that
 *   names this origin's own hub or droppen.app's canonical one (CANONICAL_HUB;
 *   and HUB_ORIGIN, when a cloud build names another), as
 *   scripts/verify-web.mjs accepts them — a shell pointed at another hub would
 *   sign in there and send it everything — and it is served with headers this
 *   worker sets, never the cached ones (a page can write those too);
 * - versioning: the browser installs a new worker only when sw.js's bytes
 *   change, which the table above makes every release (sw-register.ts also
 *   calls update() on every foreground, and when the server reports a new
 *   build). Each build keeps its own cache (BUILD_CACHE), so installing one
 *   never touches what the worker in charge opens offline from. Activate
 *   carries what this build lists from the caches before it, deletes every
 *   cache but its own, then every entry of its own this build does not list
 *   or whose bytes are not the listed ones: a release drops what it no longer
 *   has (a tab still running the build before loads its lazy chunks from the
 *   network). Bumping CACHE by hand is the kill switch — the next worker
 *   starts from an empty cache (docs/web-integrity.md);
 * - precache: the build writes the assets it boots from into PRECACHE.
 *   Installing it fetches the shell and whatever of the boot set no cache
 *   has (good) yet — the release's new app chunk, in the background, before
 *   the reload that needs it. A page boots from its language's translations
 *   too (a chunk per language but English, LANGUAGES): those of the languages
 *   this browser shows are precached with it, and no other. A page a hub
 *   serves boots from the cloud app's chunks as well (PRECACHE_CLOUD):
 *   precached there, and only there. All or nothing: an install that cannot
 *   get every one of them with the listed bytes fails, and the worker before
 *   stays in charge with its cache as it was — a release that arrives just
 *   before the network goes never costs the app it replaces its offline start;
 * - only real assets are kept under /assets/: never the HTML a server answers
 *   for a path it does not have, which cached under a script's name would be
 *   handed to the module loader for good.
 */

const CACHE = "droppen-sw-v1";
/* The cache before that name: activate carries this build's assets from it,
 * then deletes it, so an update does not cost the chunks a page already had. */
const OLD_CACHE = "rh-sw-v1";
/* Filled in by the build, after everything else in this file: the build's id
 * (web/build/service-worker.ts), which names its own cache. */
const BUILD = "";
const BUILD_CACHE = `${CACHE}-${BUILD}`;

/* Whether the cache `name` is this worker's line's: another build's, the one
 * cache every build shared before each had its own (CACHE), or the one before
 * that name. Install and activate take what this build lists from them, each
 * entry checked against INTEGRITY first; a bumped CACHE leaves them all out. */
function earlierCache(name) {
  return name !== BUILD_CACHE && (name === CACHE || name === OLD_CACHE || name.startsWith(`${CACHE}-`));
}

/* Filled in by the build; empty under `vite dev`, which never registers this. */
const PRECACHE = [];
const PRECACHE_CLOUD = [];
const INTEGRITY = {};
const SHELL_SHA256 = "";
/* The CSP sources of the shell's inline scripts ('sha256-…'), as a hub allows them. */
const SHELL_SCRIPTS = [];
/* droppen.app's canonical machine (API) origin: the hub its cloud builds'
 * shells name (my. and www.), as scripts/verify-web.mjs `CANONICAL_HUB` has
 * it. Written here, in every build, rather than filled in by a cloud build:
 * that build's worker is then the plain build's, byte for byte, and which
 * markers this worker accepts is still said by its own bytes alone — never
 * by anything it reads at run time. Accepting it in every build trusts no
 * one new: the shell must still be this build's, byte for byte, and all the
 * marker can do is point the page at droppen.app's own hub. */
const CANONICAL_HUB = "wss://api.droppen.app";
/* Filled in by a cloud build whose marker names another hub
 * (`DROPPEN_WEB_HUB_ORIGIN`, a deployment of someone else's): that origin,
 * accepted too. Empty in every other build, droppen.app's cloud builds
 * among them. */
const HUB_ORIGIN = "";
/* Filled in by the build: each language's translations but English's (its
 * words are the keys), `{prefix, files}` — the files, and how the chunk's
 * name starts in every build (`/assets/lang-ja-`). */
const LANGUAGES = {};

/* Where the offline shell is kept: every SPA route is served the same index.html. */
const SHELL = "/";
/* Where the install fetches it from: an SPA route a server answers with the
 * shell whether or not the browser is signed in. */
const ENTRY = "/sessions";

/* What may be cached under /assets/: what vite emits, and never a page. */
const ASSET_TYPE = /^(?:text\/javascript|application\/javascript|text\/css|font\/|image\/|application\/(?:wasm|json|font))/i;
function cacheableAsset(res) {
  return res.ok && ASSET_TYPE.test(res.headers.get("content-type") ?? "");
}

/* The sha256 this build lists for `path`, or undefined. */
function listedHash(path) {
  return Object.prototype.hasOwnProperty.call(INTEGRITY, path) ? INTEGRITY[path] : undefined;
}

async function sha256Hex(bytes) {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  let out = "";
  for (const b of digest) out += b.toString(16).padStart(2, "0");
  return out;
}

/* Whether `res` (left unread) is the asset at `path` as this build has it. */
async function assetMatches(path, res) {
  const want = listedHash(path);
  if (typeof want !== "string" || !cacheableAsset(res)) return false;
  try {
    return (await sha256Hex(await res.clone().arrayBuffer())) === want;
  } catch {
    return false;
  }
}

/* This origin's own hub, as the page dials it — `wss://` on https, `ws://`
 * on http (scripts/verify-web.mjs `siteHubOrigin`). */
function hubHere() {
  return `${self.location.protocol === "https:" ? "wss" : "ws"}://${self.location.host}`;
}

/* The hubs a shell's marker may name: this origin's own, droppen.app's
 * canonical one, and the one a cloud build named if it is another. */
function shellHubs() {
  return HUB_ORIGIN ? [hubHere(), CANONICAL_HUB, HUB_ORIGIN] : [hubHere(), CANONICAL_HUB];
}

/* `bytes` as one character per byte, so the string's indices are the bytes'. */
function latin1(bytes) {
  let text = "";
  for (let i = 0; i < bytes.length; i += 8192) text += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
  return text;
}

/* Whether `bytes` are this build's shell: `{marked}` when they are — as built,
 * or with the marker of a hub {@link shellHubs} names, the exact tag a hub
 * writes right after the first `<head>` — else null. A marker naming any
 * other hub (or ws:// on https, or a second one, or one anywhere else) is
 * part of the bytes, which then are not the shell's. The tag was named
 * `rh-hub` before the rename: a host not updated yet, or an older release's
 * shell, still writes it. */
async function shellCheck(bytes) {
  if (!SHELL_SHA256) return null;
  const markers = shellHubs().flatMap((hub) => [`<meta name="droppen-hub" content="${hub}" />`, `<meta name="rh-hub" content="${hub}" />`]);
  const head = latin1(bytes).indexOf("<head>");
  const at = head + "<head>".length;
  let built = bytes;
  if (head >= 0) {
    for (const marker of markers) {
      if (latin1(bytes.subarray(at, at + marker.length)) !== marker) continue;
      built = new Uint8Array(bytes.length - marker.length);
      built.set(bytes.subarray(0, at));
      built.set(bytes.subarray(at + marker.length), at);
      break;
    }
  }
  return (await sha256Hex(built)) === SHELL_SHA256 ? { marked: built !== bytes } : null;
}

/* `res` (left unread) as this build's shell: its bytes and whether a hub marked it, or null. */
async function shellOf(res) {
  if (!res.ok) return null;
  try {
    const bytes = new Uint8Array(await res.clone().arrayBuffer());
    const check = await shellCheck(bytes);
    return check && { bytes, marked: check.marked };
  } catch {
    return null;
  }
}

/* Keep `res` as the offline shell if it is this build's (its bytes only: the
 * headers it is served with are this worker's, {@link shellResponse}): the
 * shell, or null when it is not. */
async function keepShell(res) {
  const shell = await shellOf(res);
  if (shell) await (await caches.open(BUILD_CACHE)).put(SHELL, new Response(shell.bytes, { headers: { "content-type": "text/html; charset=utf-8" } }));
  return shell;
}

/* The offline shell as the page gets it: its checked bytes, and the headers
 * the server that marked it sends with it — never the cached response's,
 * which a page may have written. A hub's (marked): the host's policy, the
 * shell's own inline scripts allowed by hash and nothing
 * inline besides. One thing differs: the relays' origins, which the hub lists
 * per response and an offline worker cannot know; `https:` and `wss:` stand
 * for them in connect-src alone, so a page that comes back online still has
 * its channels — what may run (script-src) is the hub's exactly, and that is
 * what keeps foreign code out. A local server's (unmarked): the same policy
 * on its own origin, framing by itself allowed as that server allows it. */
function shellResponse(shell) {
  const hub = hubHere();
  const policy = [
    "default-src 'self'",
    ["script-src 'self'", ...SHELL_SCRIPTS].join(" "),
    "style-src 'self' 'unsafe-inline'",
    "img-src 'self' data: blob:",
    "font-src 'self' data:",
    shell.marked ? `connect-src 'self' ${hub} https: wss:` : `connect-src 'self' ${hub}`,
    "worker-src 'self' blob:",
    "manifest-src 'self'",
    "frame-src 'self'",
    shell.marked ? "frame-ancestors 'none'" : "frame-ancestors 'self'",
    "base-uri 'self'",
    "form-action 'self'",
    "object-src 'none'",
  ].join("; ");
  return new Response(shell.bytes, {
    status: 200,
    headers: {
      "content-type": "text/html; charset=utf-8",
      "cache-control": "no-cache",
      "content-security-policy": policy,
      "x-content-type-options": "nosniff",
      "referrer-policy": "no-referrer",
      "permissions-policy": "publickey-credentials-get=(self), publickey-credentials-create=(self)",
    },
  });
}

/* A listed asset from the network, checked. The browser's own HTTP cache
 * keeps /assets/ for a year: a bad copy there is passed by once, for the
 * network's. Returns the response when it is good (or not a 2xx at all: a
 * 404 is not a tampered asset), else null. */
async function fetchListed(req, path) {
  let res = await fetch(req);
  if (!res.ok || (await assetMatches(path, res))) return res;
  res = await fetch(req, { cache: "reload" });
  if (!res.ok || (await assetMatches(path, res))) return res;
  return null;
}

/* The files of the languages this browser shows, as much a part of its boot
 * set as PRECACHE: the one its own languages pick (what a page shows unless
 * told otherwise), one whose chunk is in the cache from an earlier build (a
 * page showed it), and one whose chunk of this build the browser's HTTP
 * cache has (a page fetched it before any worker saw its requests: the first
 * install), which `only-if-cached` asks without going to the network
 * (`kept`: the paths this worker's caches hold). On a
 * hub-served page (`hub`), each shown language's `cloud` translation chunk is
 * precached alongside its boot chunk so offline cloud upgrades never fall back
 * to mixed English. A language this browser has not shown is fetched when a
 * page first shows it, and kept then, as a lazy chunk is. */
async function shownLanguages(kept, hub) {
  const own = browserLanguage();
  const out = [];
  for (const [lang, { prefix, files, cloud }] of Object.entries(LANGUAGES)) {
    const shown =
      lang === own ||
      kept.some((path) => path.startsWith(prefix) || (hub && cloud && path.startsWith(cloud.prefix))) ||
      (await httpCached(files[0])) ||
      (hub && cloud && (await httpCached(cloud.files[0])));
    if (!shown) continue;
    out.push(...files);
    if (hub && cloud) out.push(...cloud.files);
  }
  return out;
}

/* The language the browser's languages pick, by the page's rule for `auto`
 * (src/i18n/match.ts `pickLanguage`, which test/sw-integrity.test.ts holds
 * this to): the first of them the app speaks, else English. Chinese in
 * Traditional script (`zh-Hant`, else Taiwan, Hong Kong or Macao) is zh-TW,
 * any other Chinese zh-CN, `ja…` ja and `en…` en; the script decides over
 * the region. */
function browserLanguage() {
  const tags = [...(Array.isArray(navigator.languages) ? navigator.languages : []), navigator.language];
  for (const tag of tags) {
    if (typeof tag !== "string" || !tag) continue;
    const [primary, ...rest] = tag.trim().replace(/_/g, "-").toLowerCase().split("-");
    if (primary === "en" || primary === "ja") return primary;
    if (primary !== "zh") continue;
    if (rest.includes("hant")) return "zh-TW";
    if (rest.includes("hans")) return "zh-CN";
    return rest.some((part) => part === "tw" || part === "hk" || part === "mo") ? "zh-TW" : "zh-CN";
  }
  return "en";
}

async function httpCached(url) {
  try {
    return (await fetch(url, { cache: "only-if-cached", mode: "same-origin" })).ok;
  } catch {
    return false;
  }
}

/* What the page gets instead of an asset whose bytes are not this build's. */
function refused(path) {
  return new Response(`${path}: its bytes are not the ones this build lists (sha256); not served\n`, {
    status: 502,
    statusText: "Integrity check failed",
    headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" },
  });
}

/* The SPA's full route set (app/router.tsx), plus cloud mode's sign-in,
 * sign-up and e-mail verification pages (features/landing/route.ts) and its
 * 「我的设备」 (features/cloud/devices-route.ts), and every other device's pages
 * under `/m/<device>/` (lib/machines/routes.ts). Only these navigations get the
 * offline shell: a `/embed/…` or download URL that fails should fail, not be
 * answered with an HTML shell that cannot possibly serve it. */
const SPA_ROUTE =
  /^\/(?:$|sessions(?:\/|$)|chat(?:\/|$)|terminals(?:\/|$)|files(?:\/|$)|settings(?:\/|$)|stats(?:\/|$)|apps\/|screens\/|signin$|signup$|verify$|devices\/?$|m\/[^/]+(?:\/|$))/;

self.addEventListener("install", (e) => {
  // Only a worker that has everything it boots from takes over. One that
  // cannot get it fails here, before asking to: the browser keeps the worker
  // in charge, whose cache this one never wrote to, and tries again with the
  // next update check.
  e.waitUntil(
    (async () => {
      await precache();
      await self.skipWaiting();
    })(),
  );
});

/* Fill this build's cache with its shell and the boot set (PRECACHE, the
 * shown languages', the cloud app's where a hub marked the shell): from a
 * cache before it where that has the listed bytes (an asset a release did not
 * change), else from the network. Throws unless every one of them is there
 * with this build's bytes at the end, read back by name — offline part way,
 * the server on another build already, or the shell rewritten on its way. */
async function precache() {
  const shell = await keepShell(await fetch(ENTRY, { cache: "no-cache" }));
  if (!shell) throw new Error(`${ENTRY}: not this build's shell`);
  const cache = await caches.open(BUILD_CACHE);
  const earlier = [];
  for (const name of await caches.keys()) if (earlierCache(name)) earlier.push(await caches.open(name));
  const kept = [];
  for (const c of [cache, ...earlier]) for (const req of await c.keys()) kept.push(new URL(req.url).pathname);
  const boot = [...PRECACHE, ...(shell.marked ? PRECACHE_CLOUD : []), ...(await shownLanguages(kept, shell.marked))];
  for (const url of boot) {
    const hit = await cache.match(url);
    if (hit !== undefined) {
      if (await assetMatches(url, hit)) continue;
      await cache.delete(url);
    }
    const res = (await carried(earlier, url)) ?? (await fetchListed(url, url));
    if (res === null || !(await assetMatches(url, res))) throw new Error(`${url}: not the bytes this build lists`);
    await cache.put(url, res);
  }
  const done = await caches.open(BUILD_CACHE);
  const back = await done.match(SHELL);
  if (back === undefined || (await shellOf(back)) === null) throw new Error(`${BUILD_CACHE} lost the shell`);
  for (const url of boot) {
    const res = await done.match(url);
    if (res === undefined || !(await assetMatches(url, res))) throw new Error(`${BUILD_CACHE} lost ${url}`);
  }
}

/* `url` from one of the `earlier` caches, if one has it with the bytes this build lists; else null. */
async function carried(earlier, url) {
  for (const cache of earlier) {
    const res = await cache.match(url);
    if (res !== undefined && (await assetMatches(url, res))) return res;
  }
  return null;
}

/* Copy the assets this build lists — and whose bytes still match — from the
 * cache `from` into `cache`, so a worker taking over keeps what the page
 * already had beyond its boot set (a lazy chunk a release did not change)
 * even if it goes offline before its next online load. Another build's shell
 * is not copied. Never throws. */
async function carryFrom(from, cache) {
  try {
    for (const req of await from.keys()) {
      const path = new URL(req.url).pathname;
      if (path === SHELL || !(path in INTEGRITY)) continue;
      if ((await cache.match(path)) !== undefined) continue;
      const res = await from.match(req);
      if (res !== undefined && (await assetMatches(path, res))) await cache.put(path, res);
    }
  } catch {
    /* not readable */
  }
}

self.addEventListener("activate", (e) => {
  e.waitUntil(
    (async () => {
      // In charge now, with everything it boots from: no cache before it is
      // what anything opens from any more.
      const cache = await caches.open(BUILD_CACHE);
      for (const name of await caches.keys()) {
        if (name === BUILD_CACHE) continue;
        if (earlierCache(name)) await carryFrom(await caches.open(name), cache);
        await caches.delete(name);
      }
      // Only what this build lists, with the bytes it lists: an asset it no
      // longer has, a copy that is not the asset, an older shell, and
      // anything else (an older worker's records) go.
      try {
        for (const req of await cache.keys()) {
          const path = new URL(req.url).pathname;
          const res = await cache.match(req);
          const good =
            res !== undefined &&
            (path === SHELL ? (await shellOf(res)) !== null : path.startsWith("/assets/") && (await assetMatches(path, res)));
          if (!good) await cache.delete(req);
        }
      } catch {
        /* nothing to prune */
      }
      // The install kept the shell; a page's script may have written over it
      // since. Failure is fine — the first successful navigation fills it in.
      if ((await cache.match(SHELL)) === undefined) {
        try {
          await keepShell(await fetch(ENTRY, { cache: "no-cache" }));
        } catch {
          /* offline */
        }
      }
      await self.clients.claim();
    })(),
  );
});

self.addEventListener("fetch", (e) => {
  const req = e.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  // `/v1/` is a Droppen hub's own API (cloud mode): never cached either.
  if (url.pathname.startsWith("/api/") || url.pathname.startsWith("/embed") || url.pathname.startsWith("/v1/")) return;
  // Plugin code is served by the instance under `/plugins/**`, at a build id in
  // the URL and never through this worker: it is not part of the shell this
  // build hashed, and must not be answered offline (docs/plugins/runtime.md §2).
  if (url.pathname === "/plugins" || url.pathname.startsWith("/plugins/")) return;

  if (req.mode === "navigate") {
    if (!SPA_ROUTE.test(url.pathname)) return;
    e.respondWith(
      (async () => {
        try {
          const res = await fetch(req);
          // Refresh the offline shell as we go, with this build's only: a
          // newer release's waits for its own worker. Served as it came
          // either way — an older worker must never stand in a release's way.
          if (res.ok) e.waitUntil(keepShell(res.clone()).catch(() => undefined));
          return res;
        } catch (err) {
          const cache = await caches.open(BUILD_CACHE);
          const hit = await cache.match(SHELL);
          if (hit !== undefined) {
            const shell = await shellOf(hit);
            if (shell) return shellResponse(shell);
            await cache.delete(SHELL);
          }
          throw err;
        }
      })(),
    );
    return;
  }

  if (url.pathname.startsWith("/assets/")) {
    const path = url.pathname;
    e.respondWith(
      (async () => {
        const cache = await caches.open(BUILD_CACHE);
        const listed = listedHash(path) !== undefined;
        const hit = await cache.match(req);
        if (hit !== undefined) {
          if (listed && (await assetMatches(path, hit))) return hit;
          // Not this build's asset, or not its bytes: never served from here.
          await cache.delete(req);
        }
        // A file this build does not list: the network's, never kept. An SPA
        // host answers missing asset paths with 200 text/html; normalize that
        // to 404 no-store so stale-chunk probes and module loaders never see
        // HTML masquerading as a script or stylesheet.
        if (!listed) {
          const res = await fetch(req);
          if (res.ok && /\btext\/html\b/i.test(res.headers.get("content-type") ?? "")) {
            return new Response("Not Found\n", {
              status: 404,
              statusText: "Not Found",
              headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" },
            });
          }
          return res;
        }
        const res = await fetchListed(req, path);
        if (res === null) return refused(path);
        if (res.ok) {
          const copy = res.clone();
          e.waitUntil(cache.put(req, copy));
        }
        return res;
      })(),
    );
  }
});

/* Web Push arrival. Payload (the server's push module): {title, body, tag, url}.
 * tag is the session key, so a chatty session collapses into one notification
 * rather than a column of them.
 *
 * The worker's badge is a flag, not a count: it has no idea how much of this
 * the user has already read. The page puts its own unread count (summed over
 * every device) back the moment the app is looked at (lib/badge.ts).
 * setAppBadge is absent in Firefox and may reject even where it exists, so it
 * gets its own waitUntil — a rejection there must not fail the push event and
 * lose the notification. */
self.addEventListener("push", (e) => {
  let data = {};
  try {
    data = e.data !== null ? e.data.json() : {};
  } catch {
    data = { body: e.data !== null ? e.data.text() : "" };
  }
  e.waitUntil(
    self.registration.showNotification(
      typeof data.title === "string" ? data.title : "Droppen",
      {
        body: typeof data.body === "string" ? data.body : "",
        tag: typeof data.tag === "string" ? data.tag : undefined,
        data: { url: typeof data.url === "string" ? data.url : "/sessions" },
        icon: "/icon-192.png",
        badge: "/icon-192.png",
      },
    ),
  );
  if ("setAppBadge" in navigator) {
    e.waitUntil(navigator.setAppBadge().catch(() => undefined));
  }
});

/* Where a tapped notification may lead: a path of this origin only, as
 * src/lib/sw-nav.ts `internalNavPath` takes it — the URL comes from a push
 * payload. A string that starts with one "/" and, resolved here, stays on
 * this origin (to the URL parser "/\host", or "/" then a tab then "/host",
 * is another host). Anything else is null. */
function internalPath(url) {
  if (typeof url !== "string" || !url.startsWith("/") || url.startsWith("//")) return null;
  try {
    const to = new URL(url, self.location.origin);
    return to.origin === self.location.origin ? `${to.pathname}${to.search}${to.hash}` : null;
  } catch {
    return null;
  }
}

/* Tapping a notification: focus an existing window and let the SPA route
 * internally (sw-register.ts listens for {type:"nav"}), so the transcript and
 * every open websocket survive. With no window open, launch straight at it.
 * Either way only to a path of this origin ({@link internalPath}). */
self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  const url = internalPath(e.notification.data?.url) ?? "/sessions";
  e.waitUntil(
    (async () => {
      const wins = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      const win = wins.find((c) => "focus" in c);
      if (win !== undefined) {
        await win.focus();
        win.postMessage({ type: "nav", url });
      } else {
        await self.clients.openWindow(url);
      }
    })(),
  );
});
