// The cloud build (`build/cloud-mode.ts`, `DROPPEN_WEB_MODE=cloud`): the
// marker, `/.well-known/droppen-hub` and `_headers` added to a finished
// `dist`, and nothing at all in a normal build.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { RETIRING_WORKER, cloudConfig, contentSecurityPolicy, headersFile, hubDocument, markShell, writeCloudBuild } from "../build/cloud-mode.js";
import { PLUGIN_FRAME_HTML } from "../build/plugin-frame.js";
import { fillServiceWorker } from "../build/service-worker.js";
// @ts-expect-error -- plain .mjs without types; runs under tsx.
import { createStatic, headersFor, parseHeaders } from "../../e2e/server/static.mjs";

const SHELL = '<!doctype html><html><head><meta charset="UTF-8" /><script>boot()</script></head><body><div id="root"></div></body></html>';
const HASH = `'sha256-${createHash("sha256").update("boot()").digest("base64")}'`;
/**
 * The plugin frame's policy (docs/plugins/cloud.md §2), written out rather than
 * read from the build: whoever loosens any part of it there has to do it here too.
 */
const FRAME_POLICY =
  "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' blob:; style-src 'unsafe-inline' blob:; img-src blob: data:; font-src blob: data:; connect-src 'none'; frame-ancestors 'self'";
/** The hub's documented hosts route (docs/hub-api/http.md). */
const HOSTS_PATH = "/.well-known/droppen-hub";
const config = cloudConfig({ DROPPEN_WEB_MODE: "cloud" });

/** A finished build, as vite leaves it: the shell, the real worker and the assets directory. */
const REAL_WORKER = "/* Droppen service worker */\nconst INTEGRITY = {};\n";
function writeDir(dir: string): void {
  writeFileSync(join(dir, "index.html"), SHELL);
  writeFileSync(join(dir, "sw.js"), REAL_WORKER);
  mkdirSync(join(dir, "assets"), { recursive: true });
}

test("only `DROPPEN_WEB_MODE=cloud` turns the cloud output on, with droppen.app's defaults", () => {
  assert.equal(cloudConfig({}), null, "the normal, attested build");
  assert.equal(cloudConfig({ DROPPEN_WEB_MODE: "self-hosted" }), null);
  assert.deepEqual(config, {
    hubOrigin: "wss://api.droppen.app",
    appOrigin: "https://my.droppen.app",
    siteOrigin: "https://www.droppen.app",
    turnstileOrigin: "https://verify.droppen.app",
    relays: [
      "https://*.relay.droppen.app",
      "wss://*.relay.droppen.app",
      "https://*.relay.xinsoftware.top",
      "wss://*.relay.xinsoftware.top",
    ],
    role: "app",
  });
  assert.equal(cloudConfig({ DROPPEN_WEB_MODE: "cloud", DROPPEN_WEB_ROLE: "site" })?.role, "site");
  assert.throws(() => cloudConfig({ DROPPEN_WEB_MODE: "cloud", DROPPEN_WEB_ROLE: "admin" }), /DROPPEN_WEB_ROLE/);
  // Every value is configuration, and a malformed one fails the build.
  const over = cloudConfig({
    DROPPEN_WEB_MODE: "cloud",
    DROPPEN_WEB_HUB_ORIGIN: "wss://hub.example",
    DROPPEN_WEB_APP_ORIGIN: "https://app.example",
    DROPPEN_WEB_SITE_ORIGIN: "https://www.example",
    DROPPEN_WEB_TURNSTILE_ORIGIN: "https://verify.example",
    DROPPEN_WEB_RELAYS: "https://relay.example wss://relay.example",
  });
  assert.equal(over?.hubOrigin, "wss://hub.example");
  assert.deepEqual(over?.relays, ["https://relay.example", "wss://relay.example"]);
  for (const bad of [
    { DROPPEN_WEB_HUB_ORIGIN: "https://api.droppen.app" },
    { DROPPEN_WEB_HUB_ORIGIN: "wss://api.droppen.app/path" },
    { DROPPEN_WEB_APP_ORIGIN: "my.droppen.app" },
    { DROPPEN_WEB_SITE_ORIGIN: "https://www.droppen.app/sessions" },
    { DROPPEN_WEB_RELAYS: "relay.example" },
  ]) {
    assert.throws(() => cloudConfig({ DROPPEN_WEB_MODE: "cloud", ...bad }), /is not/, JSON.stringify(bad));
  }
});

test("the marker goes right after `<head>`, exactly as a hub and the verifier write and remove it", () => {
  const marked = markShell(SHELL, "wss://api.droppen.app");
  assert.ok(marked.startsWith('<!doctype html><html><head><meta name="droppen-hub" content="wss://api.droppen.app" /><meta charset="UTF-8" />'));
  assert.equal(marked.split("droppen-hub").length - 1, 1);
  assert.throws(() => markShell(marked, "wss://api.droppen.app"), /already carries/);
  assert.equal(markShell("<p>x</p>", "wss://hub.example"), '<meta name="droppen-hub" content="wss://hub.example" /><p>x</p>', "a shell with no head");
});

test("the hosts document is the hub's own answer, naming the API, app and site origins", () => {
  assert.deepEqual(JSON.parse(hubDocument(config!)), {
    origin: "wss://api.droppen.app",
    app: "https://my.droppen.app",
    site: "https://www.droppen.app",
  });
});

test("the CSP is the hub's policy with the cross-origin API and relays, and the shell's inline scripts by hash", () => {
  const csp = contentSecurityPolicy(SHELL, config!);
  assert.ok(csp.startsWith(`default-src 'self'; script-src 'self' ${HASH}; `));
  assert.ok(csp.includes("connect-src 'self' https://api.droppen.app wss://api.droppen.app https://*.relay.droppen.app wss://*.relay.droppen.app https://*.relay.xinsoftware.top wss://*.relay.xinsoftware.top;"));
  assert.ok(csp.includes("frame-src 'self' https://verify.droppen.app;"));
  assert.ok(csp.includes("frame-ancestors 'none';"));
  assert.ok(csp.includes("object-src 'none'"));
  assert.ok(!csp.includes("droppen-hub") && !csp.includes("rh-hub"), "the marker is not script");
});

test("`_headers` carries CSP, Permissions-Policy, Referrer-Policy and HSTS for every file", () => {
  const headers = headersFile(SHELL, config!);
  assert.ok(headers.startsWith("/*\n  Content-Security-Policy: default-src 'self'; script-src 'self' "));
  assert.ok(headers.includes("  Permissions-Policy: publickey-credentials-get=(self), publickey-credentials-create=(self)\n"));
  assert.ok(headers.includes("  Referrer-Policy: no-referrer\n"));
  assert.ok(headers.includes("  Strict-Transport-Security: max-age=31536000; includeSubDomains\n"));
  assert.ok(headers.includes("/.well-known/droppen-hub\n  Content-Type: application/json"));
});

/** What a host with these files answers `path` with: the status, the file's text, and the headers sent with it. */
function answers(dir: string): (path: string) => { status: number; body: string; headers: Record<string, string> } {
  const serve = createStatic(dir);
  return (path) => {
    let status = 0;
    let headers = {};
    let body = "";
    serve({ method: "GET", url: path }, { writeHead: (code: number, sent: Record<string, string>) => ([status, headers] = [code, sent]), end: (sent: unknown = "") => (body = String(sent)) }, path);
    return { status, body, headers };
  };
}

test("on the app host each page goes with its own policy: the plugin frame's with the frame's alone, every other with the app's", () => {
  const dir = mkdtempSync(join(tmpdir(), "droppen-headers-"));
  try {
    const page = markShell(SHELL, config!.hubOrigin);
    writeFileSync(join(dir, "index.html"), page);
    writeFileSync(join(dir, "plugin-frame.html"), PLUGIN_FRAME_HTML);
    writeFileSync(join(dir, "_headers"), headersFile(page, config!));
    const answer = answers(dir);
    const { "content-security-policy": app, ...rest } = answer("/").headers;
    assert.equal(app, contentSecurityPolicy(page, config!));
    assert.deepEqual(answer("/plugin-frame.html"), { status: 200, body: PLUGIN_FRAME_HTML, headers: { ...rest, "content-security-policy": FRAME_POLICY } });
    // No file has these names, the frame's without `.html` among them: they are the app.
    for (const path of ["/index.html", "/sessions/x", "/plugin-frame", "/plugin-frame/", "/plugin-frame/x"]) assert.deepEqual(answer(path), answer("/"), path);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
  // Every file at its own name only, as here: no redirect from `/plugin-frame.html`, and no page at `/plugin-frame`.
  assert.match(readFileSync(new URL("../wrangler.my.jsonc", import.meta.url), "utf8"), /^\s*"html_handling": "none",$/m);
});

test("on the site host, which moves the plugin frame to its name without `.html`, both names carry the frame's policy alone", () => {
  const site = cloudConfig({ DROPPEN_WEB_MODE: "cloud", DROPPEN_WEB_ROLE: "site" })!;
  const rules = parseHeaders(headersFile(SHELL, site));
  const { "content-security-policy": policy, ...rest } = headersFor(rules, "/");
  assert.equal(policy, contentSecurityPolicy(SHELL, site));
  for (const path of ["/plugin-frame.html", "/plugin-frame"]) assert.deepEqual(headersFor(rules, path), { ...rest, "content-security-policy": FRAME_POLICY }, path);
  for (const path of ["/index.html", "/download", "/plugin-frame/x"]) assert.deepEqual(headersFor(rules, path), headersFor(rules, "/"), path);
  assert.doesNotMatch(readFileSync(new URL("../wrangler.www.jsonc", import.meta.url), "utf8"), /html_handling/);

  const dir = mkdtempSync(join(tmpdir(), "droppen-headers-"));
  try {
    writeFileSync(join(dir, "index.html"), SHELL);
    writeFileSync(join(dir, "404.html"), "none");
    writeFileSync(join(dir, "plugin-frame.html"), PLUGIN_FRAME_HTML);
    writeFileSync(join(dir, "_headers"), headersFile(SHELL, site));
    const answer = answers(dir);
    const page = answer("/");
    assert.deepEqual(answer("/plugin-frame"), { ...page, body: PLUGIN_FRAME_HTML, headers: { ...page.headers, "content-security-policy": FRAME_POLICY } });
    assert.deepEqual(answer("/plugin-frame.html"), { status: 307, body: "", headers: { location: "/plugin-frame" } });
    assert.deepEqual(answer("/plugin-frame/x"), { ...page, status: 404, body: "none" });
    assert.equal(answer("/..%2fplugin-frame.html").status, 403, "out of the site, before anything is said of a file in it");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the harness applies `_headers` as Cloudflare does", () => {
  const sent = (text: string, path: string, defaults?: Record<string, string>) => headersFor(parseHeaders(text), path, defaults);
  const all = "/*\n  X-A: 1\n  X-B: 1\n";
  assert.deepEqual(sent(`${all}/both\n  x-a: 2\n`, "/both"), { "x-a": "1, 2", "x-b": "1" }, "a second rule's value joins the first's");
  assert.deepEqual(sent(`${all}/own\n  X-A: 2\n  ! X-A\n`, "/own"), { "x-a": "2", "x-b": "1" }, "`!` takes off what earlier rules set, never its own rule's");
  assert.deepEqual(sent("/x\n  X-A: 1\n  x-a: 2\n", "/x"), { "x-a": "1, 2" }, "a name twice in one rule");
  assert.deepEqual(sent(`/own\n  ! X-A\n${all}`, "/own"), { "x-b": "1" }, "rules run in the order of their patterns, whatever the file's");
  assert.deepEqual(sent(`/a/b\n  ! X-A\n/a/*\n  X-A: 1\n/*\n  X-A: 0\n`, "/a/b"), {}, "`/*`, `/a/*`, then `/a/b`");
  assert.deepEqual(sent("/x\n  X-A: 1\n/x\n  ! X-A\n", "/x"), { "x-a": "1" }, "two blocks for one path are one rule");
  assert.deepEqual(sent("/*\n  A: 1\n/x\n  ! B\n", "/x", { a: "0", b: "0", c: "0" }), { a: "1", c: "0" }, "a value replaces the host's own, and `!` takes that off too");
  assert.deepEqual(sent("# a comment: 1\n/a/*\n  X-A: 1\n", "/a"), {}, "`/a/*` is not `/a`");
  for (const [text, why] of [
    ["/x\n  !X-A\n", /header pair/],
    ["/x\n  ! X-A: 1\n", /header pair/],
    ["/x\n  X-A\n", /header pair/],
    ["  X-A: 1\n", /no path/],
    ["/a/:name\n  X-A: 1\n", /does not read/],
    ["https://example.com/*\n  X-A: 1\n", /does not read/],
  ] as const) assert.throws(() => parseHeaders(text), why, text);
});

test("the site role allows no WebAuthn, frames nothing and calls only itself and the HTTP API", () => {
  const site = cloudConfig({ DROPPEN_WEB_MODE: "cloud", DROPPEN_WEB_ROLE: "site" })!;
  const csp = contentSecurityPolicy(SHELL, site);
  // Its pages ask the hub for the latest release, join the waitlist and, on the apex, run the move notice.
  assert.ok(csp.includes("connect-src 'self' https://api.droppen.app;"));
  assert.ok(csp.includes("frame-src 'none';"));
  assert.ok(csp.includes("frame-ancestors 'none';"));
  assert.ok(csp.includes("object-src 'none'"));
  assert.ok(!csp.includes("wss://api.droppen.app"), "the site opens no socket");
  assert.ok(!csp.includes("relay.droppen.app"), "nor a relay");
  assert.ok(!csp.includes("railway.app"), "nor a relay's current host");
  assert.ok(!csp.includes("verify.droppen.app"), "and frames no Turnstile page");
  const headers = headersFile(SHELL, site);
  assert.ok(headers.includes("  Permissions-Policy: publickey-credentials-get=(), publickey-credentials-create=()\n"));
  assert.ok(headers.includes("  Referrer-Policy: no-referrer\n"));
  assert.ok(headers.includes("  Strict-Transport-Security: max-age=31536000; includeSubDomains\n"));
});

test("a cloud build writes the marker, the hosts document and `_headers` — and never a build attestation", () => {
  const dir = mkdtempSync(join(tmpdir(), "cloud-build-"));
  try {
    writeDir(dir);
    writeCloudBuild(dir, config!);
    assert.ok(readFileSync(join(dir, "index.html"), "utf8").includes('<meta name="droppen-hub" content="wss://api.droppen.app" />'));
    assert.equal(JSON.parse(readFileSync(join(dir, HOSTS_PATH), "utf8")).origin, "wss://api.droppen.app");
    assert.ok(readFileSync(join(dir, "_headers"), "utf8").includes("Content-Security-Policy:"));
    // The hub owns `/.well-known/droppen-build`; a static host must not answer it,
    // so the verifier falls back to the release's attested manifest.
    assert.equal(readdirSync(join(dir, ".well-known")).sort().join(","), "droppen-hub");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

/**
 * A build of `index.html` and one asset with the real worker, as vite.config.ts
 * leaves it: `fillServiceWorker` (told the cloud build's hub, if any), then the
 * cloud files (`writeCloudBuild`) for `cloud`. Its directory.
 */
function realBuild(cloud: ReturnType<typeof cloudConfig>): string {
  const dir = mkdtempSync(join(tmpdir(), "cloud-real-"));
  writeFileSync(join(dir, "index.html"), SHELL);
  mkdirSync(join(dir, "assets"), { recursive: true });
  writeFileSync(join(dir, "assets", "app-1.js"), "boot()");
  writeFileSync(join(dir, "sw.js"), readFileSync(new URL("../public/sw.js", import.meta.url)));
  fillServiceWorker(dir, ["/assets/app-1.js"], { hubOrigin: cloud?.hubOrigin });
  if (cloud) writeCloudBuild(dir, cloud);
  return dir;
}

test("with droppen.app's defaults, the app's worker is the plain build's, byte for byte; another hub's is not", () => {
  const plain = realBuild(null);
  const app = realBuild(config);
  const other = realBuild(cloudConfig({ DROPPEN_WEB_MODE: "cloud", DROPPEN_WEB_HUB_ORIGIN: "wss://hub.example" }));
  try {
    assert.deepEqual(readFileSync(join(app, "sw.js")), readFileSync(join(plain, "sw.js")), "my.'s /sw.js is the attested one");
    assert.match(readFileSync(join(plain, "sw.js"), "utf8"), /^const HUB_ORIGIN = "";$/m);
    assert.ok(readFileSync(join(app, "index.html"), "utf8").includes('<meta name="droppen-hub" content="wss://api.droppen.app" />'));
    // A deployment of someone else's still works: its worker names its hub, and is not the attested one.
    assert.match(readFileSync(join(other, "sw.js"), "utf8"), /^const HUB_ORIGIN = "wss:\/\/hub\.example";$/m);
    assert.ok(readFileSync(join(other, "index.html"), "utf8").includes('<meta name="droppen-hub" content="wss://hub.example" />'));
    assert.notDeepEqual(readFileSync(join(other, "sw.js")), readFileSync(join(plain, "sw.js")));
  } finally {
    for (const dir of [plain, app, other]) rmSync(dir, { recursive: true, force: true });
  }
});

test("the app and site roles differ only in `_headers` and the site's retiring worker", () => {
  const app = mkdtempSync(join(tmpdir(), "cloud-app-"));
  const site = mkdtempSync(join(tmpdir(), "cloud-site-"));
  try {
    for (const dir of [app, site]) writeDir(dir);
    writeCloudBuild(app, config!);
    writeCloudBuild(site, cloudConfig({ DROPPEN_WEB_MODE: "cloud", DROPPEN_WEB_ROLE: "site" })!);
    assert.equal(readFileSync(join(app, "index.html"), "utf8"), readFileSync(join(site, "index.html"), "utf8"), "the marked shell");
    assert.equal(readFileSync(join(app, HOSTS_PATH), "utf8"), readFileSync(join(site, HOSTS_PATH), "utf8"), "the hosts document");
    assert.notEqual(readFileSync(join(app, "_headers"), "utf8"), readFileSync(join(site, "_headers"), "utf8"), "the headers differ");
    assert.equal(readFileSync(join(app, "sw.js"), "utf8"), REAL_WORKER, "the app keeps its own worker");
    assert.equal(readFileSync(join(site, "sw.js"), "utf8"), RETIRING_WORKER, "the site retires any worker left there");
    assert.deepEqual(readdirSync(app).sort(), [".well-known", "_headers", "assets", "index.html", "sw.js"]);
    assert.deepEqual(readdirSync(site).sort(), [".well-known", "_headers", "assets", "index.html", "sw.js"]);
  } finally {
    rmSync(app, { recursive: true, force: true });
    rmSync(site, { recursive: true, force: true });
  }
});
