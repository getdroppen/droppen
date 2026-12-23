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
 *   and still do. Only under its own URL (no query, this origin), answered
 *   200 by that URL with a content type its kind takes (ASSET_KINDS), and
 *   kept rebuilt from those bytes with that type alone: nothing else of the
 *   response it came in (a Vary, an encoding) goes with it. It is kept under
 *   the worker's own request (COPY), which no copy kept any other way
 *   shares. A cached copy that does not pass is deleted and fetched again; a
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
 *   never touches what the worker in charge opens offline from: an install
 *   deletes no cache but the one it made itself, and one an install left
 *   part way (INSTALLING). Activate alone lets go of other caches: of those
 *   there were when its install began (BEFORE), as they were then — not one
 *   an install has filled again since — and only once its own holds
 *   its shell and everything it boots from (`repair`), taking what is
 *   missing from them or the network. It carries what this build lists of
 *   theirs, deletes them, then every entry of its own this build does not
 *   list or whose bytes are not the listed ones — a release drops what it no
 *   longer has (a tab still running the build before loads its lazy chunks
 *   from the network). Until its cache is whole they all stay; an online
 *   navigation then repairs this build's cache, and never deletes another
 *   (it may be a newer release's). Bumping CACHE by hand is the kill switch
 *   — the next worker takes nothing from any earlier cache
 *   (docs/web-integrity.md);
 * - precache: the build writes the assets it boots from into PRECACHE.
 *   Installing it fetches the shell and whatever of the boot set no cache
 *   has (good) yet — the release's new app chunk, in the background, before
 *   the reload that needs it. A page boots from its language's translations
 *   too (a chunk per language but English, LANGUAGES): those of the languages
 *   this browser shows are precached with it, and no other. A page a hub
 *   serves boots from the cloud app's chunks as well (PRECACHE_CLOUD):
 *   precached there, and only there. All or nothing: an install that cannot
 *   get every one of them with the listed bytes fails, deletes the cache it
 *   made, and the worker before stays in charge with its cache as it was —
 *   a release that arrives just before the network goes never costs the app
 *   it replaces its offline start;
 * - only real assets are kept under /assets/: never the HTML a server answers
 *   for a path it does not have, which cached under a script's name would be
 *   handed to the module loader for good.
 */

const CACHE = "droppen-sw-v1";
/* The cache before that name: activate carries this build's assets from it,
 * then deletes it, so an update does not cost the chunks a page already had.
 * Only while CACHE is the name it preceded: a bumped CACHE (the kill switch)
 * takes nothing from it either. */
const OLD_CACHE = CACHE === "droppen-sw-v1" ? "rh-sw-v1" : "";
/* Filled in by the build, after everything else in this file: the build's id
 * (web/build/service-worker.ts), which names its own cache. */
const BUILD = "";
const BUILD_CACHE = `${CACHE}-${BUILD}`;

/* Whether the cache `name` is this worker's line's: another build's, the one
 * cache every build shared before each had its own (CACHE), or the one before
 * that name. Install and activate take what this build lists from them, each
 * entry checked against INTEGRITY first; a bumped CACHE leaves them all out. */
function earlierCache(name) {
  return name !== BUILD_CACHE && (name === CACHE || (OLD_CACHE !== "" && name === OLD_CACHE) || name.startsWith(`${CACHE}-`));
}

/* Where a build's cache says an install is filling it: put there first by
 * every install, on the cache it fills, and taken off once it has
 * everything it boots from. A scope's installs run one at a time, so one
 * still there when an install begins is an install that died part way (the
 * browser closed, the worker stopped), whatever its line: that install
 * deletes its cache. A cache without it is never an install's to delete,
 * whatever it holds: it may be the one the worker in charge opens offline
 * from. */
const INSTALLING = "/__droppen-sw/installing";

/* Where a build's cache keeps its install's note: an id of that install's
 * own (`install`), and the caches there were when it began (`before`), each
 * by its name and the install that had filled it last (its note's id, or
 * null) — the ones its activate may let go of, and only as they were then
 * (`retirable`). It stays as long as the cache does. */
const BEFORE = "/__droppen-sw/before";

function record(value) {
  return new Response(JSON.stringify(value), { headers: { "content-type": "application/json" } });
}

/* Whether the cache `name` carries an install's mark: one is filling it, or left it part way. */
async function installing(name) {
  return (await (await caches.open(name)).match(INSTALLING)) !== undefined;
}

/* The install that filled `cache` last, as its note names it; null when it
 * has no note, or one that names none. Throws when its note cannot be read:
 * then which install filled it cannot be told. */
async function filledBy(cache) {
  const note = await cache.match(BEFORE);
  if (note === undefined) return null;
  const value = await note.json();
  return typeof value?.install === "string" ? value.install : null;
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
/* The content types an asset may have by its kind (its name's extension): a
 * script only a JavaScript type and a stylesheet only CSS, as the browser's
 * loaders insist; a font a font's, an image an image's. An extension not here
 * is held to ASSET_TYPE alone. */
const SCRIPT_TYPE = /^(?:text|application)\/(?:x-)?(?:java|ecma)script$/i;
const FONT_TYPE = /^(?:font\/|application\/(?:x-)?font)/i;
const IMAGE_TYPE = /^image\//i;
const ASSET_KINDS = {
  js: SCRIPT_TYPE,
  mjs: SCRIPT_TYPE,
  css: /^text\/css$/i,
  json: /^application\/(?:[\w.-]+\+)?json$/i,
  wasm: /^application\/wasm$/i,
  woff2: FONT_TYPE,
  woff: FONT_TYPE,
  ttf: FONT_TYPE,
  otf: FONT_TYPE,
  svg: /^image\/svg\+xml$/i,
  png: IMAGE_TYPE,
  jpg: IMAGE_TYPE,
  jpeg: IMAGE_TYPE,
  gif: IMAGE_TYPE,
  webp: IMAGE_TYPE,
  avif: IMAGE_TYPE,
  ico: IMAGE_TYPE,
};

/* Whether an asset at `path` may be served with the content type `type` (its essence: no parameters). */
function typeFits(path, type) {
  const ext = /\.([a-z0-9]+)$/i.exec(path)?.[1]?.toLowerCase();
  const kind = ext !== undefined && Object.prototype.hasOwnProperty.call(ASSET_KINDS, ext) ? ASSET_KINDS[ext] : null;
  return kind !== null ? kind.test(type) : ASSET_TYPE.test(type);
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

/* The listed path `url` is, when it is exactly a listed asset's URL: of this
 * origin, with no query or fragment — not even an empty one (a bare `?`).
 * Else null. */
function assetPath(url) {
  try {
    const at = new URL(url, self.location.origin);
    return at.href === new URL(at.pathname, self.location.origin).href && listedHash(at.pathname) !== undefined ? at.pathname : null;
  } catch {
    return null;
  }
}

/* `res` (left unread) as the asset `url` names, when it is exactly that: a
 * listed asset's own URL (`assetPath`), answered 200 by that URL itself and
 * not a redirect to another, with a content type its kind takes, and the
 * bytes this build lists for it. Returned rebuilt from those bytes with that
 * content type and nothing else of the response — no Vary, encoding or
 * length it was sent or kept with. Else null. */
async function checkedAsset(url, res) {
  const path = assetPath(url);
  if (path === null || res === undefined || res === null || res.status !== 200 || res.redirected) return null;
  if (res.url !== "" && assetPath(res.url) !== path) return null;
  const type = res.headers.get("content-type") ?? "";
  if (!typeFits(path, type.split(";")[0].trim())) return null;
  try {
    const bytes = await res.clone().arrayBuffer();
    if ((await sha256Hex(bytes)) !== listedHash(path)) return null;
    return new Response(bytes, { status: 200, headers: { "content-type": type } });
  } catch {
    return null;
  }
}

/* The request header the worker keeps its own copy of an asset under, and
 * the one header that copy's Vary names. A copy kept any other way (by an
 * older worker, or a page) has a request without it: no request of theirs
 * matches the worker's copy, so each of them can be deleted by its own
 * request while the worker's stays. The worker looks its copies up
 * regardless of Vary. */
const COPY = "X-Droppen-Copy";

/* The request the worker keeps its copy of the asset `path` under. */
function ownRequest(path) {
  return new Request(new URL(path, self.location.origin).href, { headers: { [COPY]: "1" } });
}

/* Whether `res` is kept as this worker keeps an asset: its content type, and a Vary on COPY. */
function ownForm(res) {
  const names = [...res.headers.keys()];
  return names.length === 2 && names[0] === "content-type" && names[1] === "vary" && res.headers.get("vary") === COPY;
}

/* Keep `good` (an asset as `checkedAsset` rebuilt it) as the asset `path` in
 * `cache`, as this worker keeps one: under its own request, with its bytes,
 * its content type and a Vary on COPY. */
async function keep(cache, path, good) {
  const bytes = await good.clone().arrayBuffer();
  await cache.put(ownRequest(path), new Response(bytes, { status: 200, headers: { "content-type": good.headers.get("content-type") ?? "", vary: COPY } }));
}

/* The first of `copies` that is the listed asset `path` (`checkedAsset`), rebuilt; else null. */
async function firstGood(path, copies) {
  for (const copy of copies) {
    const good = await checkedAsset(path, copy);
    if (good !== null) return good;
  }
  return null;
}

/* `cache`'s copy of the listed asset `path`, rebuilt, when one is the one
 * this build lists; else null. A cache may keep a URL once per variant (by
 * the Vary each copy was kept with): every one is looked at. */
async function goodCopy(cache, path) {
  return firstGood(path, await cache.matchAll(path, { ignoreVary: true }));
}

/* This build's copy of the listed asset `path`, as `goodCopy` finds it, and
 * from then on the one copy, kept as this worker keeps an asset (`keep`).
 * None of its copies the asset: each kept otherwise goes, by its own
 * request, and the cache is looked at once more. Never all of them by their
 * URL: the worker may have kept a good copy since they were looked at (for
 * another request), and a bad one under its own request stays until a good
 * one is kept over it. A good one kept otherwise (with other headers, or
 * other copies beside it) is kept the worker's way first, then read back;
 * only once that copy is there with the listed bytes does every other copy
 * go, each by its own request, which never matches the worker's. A write
 * that fails (no room), or a read-back that does not pass, deletes nothing:
 * a good copy stays, and the asset is returned all the same. */
async function ownCopy(cache, path) {
  const copies = await cache.matchAll(path, { ignoreVary: true });
  const good = await firstGood(path, copies);
  if (good === null) {
    for (const req of await cache.keys(path, { ignoreVary: true })) {
      if (req.headers.get(COPY) !== "1") await cache.delete(req);
    }
    return goodCopy(cache, path);
  }
  if (copies.length === 1 && ownForm(copies[0])) return good;
  try {
    await keep(cache, path, good);
    if ((await firstGood(path, (await cache.matchAll(path, { ignoreVary: true })).filter(ownForm))) === null) return good;
    for (const req of await cache.keys(path, { ignoreVary: true })) {
      if (req.headers.get(COPY) !== "1") await cache.delete(req);
    }
  } catch {
    /* as it was, a good copy among them */
  }
  return good;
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
  if (res === undefined || !res.ok) return null;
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

/* A listed asset from the network, checked (`checkedAsset`): rebuilt from its
 * bytes when they are this build's, else null — or, when the network has no
 * asset there at all (an answer that is not a success: a 404 is not a
 * tampered asset), its answer as it is. Any success but a complete 200 of
 * those bytes (a 203, a 206) is not the asset. The browser's own HTTP cache
 * keeps /assets/ for a year: a bad copy there is passed by once, for the
 * network's. */
async function fetchListed(req, path) {
  for (const init of [undefined, { cache: "reload" }]) {
    const res = await fetch(req, init);
    if (!res.ok) return res;
    const good = await checkedAsset(path, res);
    if (good !== null) return good;
  }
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

/* The caches of this worker's line but its own (`earlierCache`), opened. */
async function earlierCaches() {
  const out = [];
  for (const name of await caches.keys()) if (earlierCache(name)) out.push(await caches.open(name));
  return out;
}

/* What this build boots from on a page whose shell a hub `marked` or not:
 * PRECACHE, the cloud app's chunks on a hub's page, and the shown languages'
 * (`shownLanguages`, asked of what the caches `kept` hold). */
async function bootSet(marked, kept) {
  const paths = [];
  for (const cache of kept) for (const req of await cache.keys()) paths.push(new URL(req.url).pathname);
  return [...PRECACHE, ...(marked ? PRECACHE_CLOUD : []), ...(await shownLanguages(paths, marked))];
}

/* Put `url` in `cache` with the bytes this build lists: as `cache` has it,
 * else as one of the `earlier` caches does (an asset a release did not
 * change), else from the network. Throws when none of them has it. */
async function fill(cache, earlier, url) {
  if ((await ownCopy(cache, url)) !== null) return;
  for (const from of earlier) {
    const good = await goodCopy(from, url);
    if (good !== null) return keep(cache, url, good);
  }
  const res = await fetchListed(url, url);
  if (res === null || !res.ok) throw new Error(`${url}: not the bytes this build lists`);
  await keep(cache, url, res);
}

/* Whether two shells' bytes are the same. */
function sameBytes(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

/* What of `shell` and the boot set `boot` this build's cache does not hold
 * with this build's bytes — the cache opened by name, so one deleted since is
 * an empty one, and the shell this very one, marked or not as it is: [] when
 * all of it is there. */
async function missing(boot, shell) {
  const cache = await caches.open(BUILD_CACHE);
  const out = [];
  const kept = await shellOf(await cache.match(SHELL));
  if (kept === null || kept.marked !== shell.marked || !sameBytes(kept.bytes, shell.bytes)) out.push(SHELL);
  for (const url of boot) if ((await goodCopy(cache, url)) === null) out.push(url);
  return out;
}

/* Fill this build's cache with its shell and the boot set — or, when any of
 * it cannot be had with the bytes this build lists (offline part way, the
 * server on another build already, the shell rewritten on its way, no
 * room), delete the cache it made and throw. Read back by name at the end
 * against the shell it fetched: a cache deleted under it, or another shell
 * written over this one since, fails it too. Of every other cache it deletes
 * only one an install left part way (INSTALLING); the rest it notes for its
 * activate (BEFORE). */
async function precache() {
  const before = [];
  for (const name of await caches.keys()) {
    if (name === BUILD_CACHE) continue;
    if (await installing(name)) await caches.delete(name);
    else {
      try {
        before.push({ name, install: await filledBy(await caches.open(name)) });
      } catch {
        /* its note not to be read: not this build's to let go of */
      }
    }
  }
  // This install's own cache when it makes it, or finds it marked or empty
  // (an earlier try of this very build stopped part way): the one cache it
  // may delete again. Made and marked within the rollback.
  let made = false;
  try {
    made = !(await caches.has(BUILD_CACHE)) || (await installing(BUILD_CACHE)) || (await (await caches.open(BUILD_CACHE)).keys()).length === 0;
    const cache = await caches.open(BUILD_CACHE);
    await cache.put(INSTALLING, record({ build: BUILD }));
    const shell = await keepShell(await fetch(ENTRY, { cache: "no-cache" }));
    if (!shell) throw new Error(`${ENTRY}: not this build's shell`);
    const earlier = await earlierCaches();
    const boot = await bootSet(shell.marked, [cache, ...earlier]);
    for (const url of boot) await fill(cache, earlier, url);
    // Noted last, while still marked: one that fails before this leaves no
    // note of its own, and an activate that noted this cache sees either the
    // mark or another install's id from here on.
    await cache.put(BEFORE, record({ install: crypto.randomUUID(), before }));
    // Unmarked, then read back: a cache deleted under it is, by name, an
    // empty one by now, with neither the mark to take off nor what it put in.
    if (!(await (await caches.open(BUILD_CACHE)).delete(INSTALLING))) throw new Error(`${BUILD_CACHE}: lost its mark`);
    const lost = await missing(boot, shell);
    if (lost.length > 0) throw new Error(`${BUILD_CACHE} lost ${lost.join(", ")}`);
  } catch (err) {
    // A cache of this build there before is kept, unmarked: what it had, and
    // what this install wrote there since (a shell, assets), never put back
    // as it was.
    if (made) await caches.delete(BUILD_CACHE).catch(() => undefined);
    else await caches.open(BUILD_CACHE).then((cache) => cache.delete(INSTALLING)).catch(() => undefined);
    throw err;
  }
}

/* Copy the assets this build lists — under their own URL only, never a
 * query's variant or another origin's, and with the listed bytes — from the
 * cache `from` into `cache` where that has no good copy, so a worker taking
 * over keeps what the page already had beyond its boot set (a lazy chunk a
 * release did not change) even if it goes offline before its next online
 * load. Another build's shell is not copied. One that cannot be read stays
 * behind; never throws. */
async function carryFrom(from, cache) {
  let keys;
  try {
    keys = await from.keys();
  } catch {
    return;
  }
  for (const req of keys) {
    try {
      const path = assetPath(req.url);
      if (path === null || (await ownCopy(cache, path)) !== null) continue;
      const good = await goodCopy(from, path);
      if (good !== null) await keep(cache, path, good);
    } catch {
      /* this one stays behind */
    }
  }
}

/* Make this build's cache hold its shell (fetched again if a page wrote over
 * it) and everything it boots from, what is missing taken from an earlier
 * cache or the network where they have it. Writes this build's cache alone.
 * Whether it holds all of it now: for a shell a hub marked (true) or not
 * (false), or null when it does not. */
async function repair() {
  const cache = await caches.open(BUILD_CACHE);
  let shell = await shellOf(await cache.match(SHELL));
  if (shell === null) {
    // Not this build's (a page wrote it, say): never served, so gone at once.
    await cache.delete(SHELL);
    try {
      shell = await keepShell(await fetch(ENTRY, { cache: "no-cache" }));
    } catch {
      /* offline */
    }
  }
  if (!shell) return null;
  const earlier = await earlierCaches();
  const boot = await bootSet(shell.marked, [cache, ...earlier]);
  for (const url of boot) {
    try {
      await fill(cache, earlier, url);
    } catch {
      /* offline, or not to be had: stays missing */
    }
  }
  return (await missing(boot, shell)).length === 0 ? shell.marked : null;
}

/* The caches activate may let go of: those there were when this build's
 * install began, as it noted them (BEFORE), `{name, install}`. One made
 * since — a newer release's, being installed or installed meanwhile, of this
 * line or another — is never among them; none is, when the note is gone. */
async function retirable() {
  const note = await (await caches.open(BUILD_CACHE)).match(BEFORE);
  const before = note === undefined ? [] : (await note.json()).before;
  return Array.isArray(before)
    ? before.filter((c) => typeof c?.name === "string" && c.name !== BUILD_CACHE && (c.install === null || typeof c.install === "string"))
    : [];
}

/* Whether the cache `name` is still as this build's install noted it: there,
 * with no install's mark on it, and filled last by the same install
 * (`install`). One an install has taken up since — its build installed
 * again, into the cache it had — is that build's again. */
async function asNoted(name, install) {
  if (!(await caches.has(name))) return false;
  const cache = await caches.open(name);
  if ((await cache.match(INSTALLING)) !== undefined) return false;
  try {
    return (await filledBy(cache)) === install;
  } catch {
    // Its note not to be read: who filled it last cannot be told, so it stays.
    return false;
  }
}

/* Let go of the caches `noted` (`retirable`), this build's cache whole: of
 * each still as it was noted (`asNoted`), what this build lists carried
 * over, then the cache deleted, once it is looked at again — then this
 * build's own pruned to what it lists: an asset it no longer has, a copy
 * that is not the asset, an older shell, and anything else (an older
 * worker's records) go, but its install's note. */
async function retire(noted) {
  const cache = await caches.open(BUILD_CACHE);
  for (const { name, install } of noted) {
    if (!(await asNoted(name, install))) continue;
    if (earlierCache(name)) await carryFrom(await caches.open(name), cache);
    // An install may have taken it up while its assets were carried.
    if (await asNoted(name, install)) await caches.delete(name);
  }
  const here = new URL(SHELL, self.location.origin).href;
  const note = new URL(BEFORE, self.location.origin).href;
  for (const req of await cache.keys()) {
    try {
      if (req.url === note) continue;
      if (req.url === here) {
        if ((await shellOf(await cache.match(req))) === null) await cache.delete(req);
        continue;
      }
      const path = assetPath(req.url);
      if (path === null) await cache.delete(req, { ignoreVary: true });
      else await ownCopy(cache, path);
    } catch {
      /* left for the next */
    }
  }
}

/* Which shell this build's cache is known to hold with everything that
 * shell boots from: a hub's (true), a local server's (false), or neither
 * yet (null). */
let wholeFor = null;

/* After an online navigation that brought this build's `shell` (kept, a hub's
 * or not): unless this build's cache is known whole for that shell, make it
 * so — activate could not (offline, say), or the same build now comes from
 * the other kind of server. Asked cheaply first: whether that shell is the
 * one kept, and every entry of its boot set (`bootSet`: the cloud app's
 * chunks on a hub's page, the shown languages') is there at all (a copy
 * that is not the asset is caught when it is asked for). Writes this
 * build's cache alone: another cache is never this worker's to delete here
 * — it may be a newer release's, installed since. */
async function repairIfPending(shell) {
  if (wholeFor === shell.marked) return;
  const cache = await caches.open(BUILD_CACHE);
  const kept = await shellOf(await cache.match(SHELL));
  if (kept !== null && kept.marked === shell.marked) {
    let there = true;
    for (const url of await bootSet(kept.marked, [cache, ...(await earlierCaches())])) {
      if ((await cache.match(url, { ignoreVary: true })) === undefined) there = false;
    }
    if (there) {
      wholeFor = kept.marked;
      return;
    }
  }
  wholeFor = await repair();
}

self.addEventListener("activate", (e) => {
  e.waitUntil(
    (async () => {
      // In charge now. What was there before it goes once its own cache is
      // whole, and only then: until then all of it stays.
      const before = await retirable().catch(() => []);
      wholeFor = await repair().catch(() => null);
      if (wholeFor !== null) await retire(before).catch(() => undefined);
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
          if (res.ok) {
            e.waitUntil(
              keepShell(res.clone())
                .then((shell) => shell && repairIfPending(shell))
                .catch(() => undefined),
            );
          }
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
        // A listed asset's own URL only: a query's variant is another request.
        const listed = assetPath(req.url) !== null;
        if (listed) {
          const good = await ownCopy(cache, path);
          if (good !== null) return good;
        } else if ((await cache.match(req, { ignoreVary: true })) !== undefined) {
          // Not this build's asset: never served from here.
          await cache.delete(req, { ignoreVary: true });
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
        // Kept if there is room: served either way.
        if (res.ok) e.waitUntil(keep(cache, path, res).catch(() => undefined));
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
  const sent = internalPath(e.notification.data?.url) ?? "/sessions";
  // A notice about a scheduled task (tag `schedule/<id>`) is sent with the
  // settings page's bare address, which opens its first section: go to the
  // tasks. An address that says more than that is taken as it is.
  const url =
    sent === "/settings" && e.notification.tag?.startsWith("schedule/") ? "/settings?section=scheduled%20tasks" : sent;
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
