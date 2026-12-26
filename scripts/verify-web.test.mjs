// Tests for scripts/verify-web.mjs: `node --test scripts/verify-web.test.mjs`.
//
// The CLI runs against a fake hub and a fake GitHub on 127.0.0.1 (nothing
// leaves the machine). VERIFY_WEB_SCRIPT points the tests at another copy of
// the script, which is how each fix is shown to be load-bearing.

import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, describe, test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { digestOf, filesOf, FORMAT, siteOf, workerProblems as manifestWorkerProblems } from "./web-manifest.mjs";

const script = process.env.VERIFY_WEB_SCRIPT ?? fileURLToPath(new URL("./verify-web.mjs", import.meta.url));
const manifestScript = fileURLToPath(new URL("./web-manifest.mjs", import.meta.url));
const { CANONICAL_HUB, checkedRedirect, externalScripts, fileToPage, formatExternalScripts, indexToRoot, markerProblem, PAGE_ACCEPT, pagePolicy, pluginFramePolicy, RETIRING_WORKER, scriptPolicy, siteApiOrigin, siteHubOrigin, unmark, workerProblems, workerTable } = await import(pathToFileURL(script).href);

/** `text` as a regular expression that matches it literally: every special escaped. */
const escapeRegExp = (text) => text.replace(/[\\^$.*+?()[\]{}|/-]/g, "\\$&");

const INLINE = "window.boot=1";
const INLINE_HASH = `'sha256-${createHash("sha256").update(INLINE).digest("base64")}'`;
/** The policy the hub serves the web app with (docs/hub-api/http.md). */
const HUB_CSP = `default-src 'self'; script-src 'self' ${INLINE_HASH}; style-src 'self' 'unsafe-inline'; connect-src 'self' wss://hub.example; frame-ancestors 'none'; object-src 'none'`;
/** The hub's whole policy, as its golden tests have it. */
const HUB_CSP_FULL = `default-src 'self'; script-src 'self' ${INLINE_HASH}; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' wss://hub.example; worker-src 'self' blob:; manifest-src 'self'; frame-src https://verify.example; frame-ancestors 'none'; base-uri 'self'; form-action 'self'; object-src 'none'`;
/** The hub's documented hosts route (docs/hub-api/http.md). */
const HOSTS_PATH = "/.well-known/droppen-hub";
/** What a cloud build's app-role `_headers` carries (web/build/cloud-mode.ts). */
const CLOUD_APP_CSP = `default-src 'self'; script-src 'self' ${INLINE_HASH}; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' https://api.droppen.app wss://api.droppen.app https://*.relay.droppen.app wss://*.relay.droppen.app; worker-src 'self' blob:; manifest-src 'self'; frame-src https://verify.droppen.app; frame-ancestors 'none'; base-uri 'self'; form-action 'self'; object-src 'none'`;

// ------------------------------------------------------------------ units

describe("the droppen-hub marker", () => {
  test("a site's own hub origin is wss:// on https and ws:// on http", () => {
    assert.equal(siteHubOrigin("https://droppen.app"), "wss://droppen.app");
    assert.equal(siteHubOrigin("http://127.0.0.1:8080"), "ws://127.0.0.1:8080");
  });

  test("the marker, and its rh-hub predecessor, are removed from the shell", () => {
    for (const name of ["droppen-hub", "rh-hub"]) {
      const shell = Buffer.from(`<html><head><meta name="${name}" content="wss://evil.example" /><title>x</title></head></html>`);
      const { body, origin, marker } = unmark(shell);
      assert.equal(body.toString(), "<html><head><title>x</title></head></html>");
      assert.equal(origin, "wss://evil.example");
      assert.equal(marker, name);
    }
  });

  test("only the site's own origin, its canonical API origin, or one passed explicitly, is accepted", () => {
    const { origin } = unmark(Buffer.from('<html><head><meta name="droppen-hub" content="wss://evil.example" /><title>x</title></head></html>'));
    assert.match(markerProblem(origin, ["wss://droppen.app"]), /pointed at the hub wss:\/\/evil\.example/);
    assert.equal(markerProblem(origin, ["wss://droppen.app", "wss://evil.example"]), null);
    assert.equal(markerProblem("wss://DROPPEN.app", ["wss://droppen.app"]), null);
    assert.equal(markerProblem(null, ["wss://droppen.app"]), null, "no marker: the page talks to no hub");
  });

  test("droppen.app's hosts may name the canonical API origin; another hub's pages stay on their own", () => {
    assert.equal(CANONICAL_HUB, "wss://api.droppen.app");
    for (const site of ["https://my.droppen.app", "https://www.droppen.app", "https://droppen.app"]) assert.equal(siteApiOrigin(site), CANONICAL_HUB);
    assert.equal(siteApiOrigin("https://hub.example"), null);
    assert.equal(siteApiOrigin("https://evildroppen.app"), null);
    // The accepted set is the site's own plus its API origin: a shell marked either way passes.
    const accepted = [siteHubOrigin("https://my.droppen.app"), siteApiOrigin("https://my.droppen.app")];
    assert.equal(markerProblem("wss://api.droppen.app", accepted), null);
    assert.equal(markerProblem("wss://my.droppen.app", accepted), null);
    assert.match(markerProblem("wss://evil.example", accepted), /not wss:\/\/my\.droppen\.app or wss:\/\/api\.droppen\.app/);
  });
});

describe("a redirect", () => {
  const sites = ["https://my.droppen.app", "https://www.droppen.app", "https://droppen.app"];
  test("to the same path on another site of the run is checked there", () => {
    assert.equal(checkedRedirect("https://www.droppen.app/", "https://droppen.app", "/", sites), "https://www.droppen.app");
    assert.equal(checkedRedirect("https://my.droppen.app/link", "https://www.droppen.app", "/link", sites), "https://my.droppen.app");
    assert.equal(checkedRedirect("https://MY.droppen.app:443/signin", "https://droppen.app", "/signin", sites), "https://my.droppen.app");
  });
  test("anywhere else is not", () => {
    for (const [location, from, path] of [
      ["https://evil.example/", "https://droppen.app", "/"],
      ["https://www.droppen.app/elsewhere", "https://droppen.app", "/"],
      ["https://www.droppen.app/?x=1", "https://droppen.app", "/"],
      ["https://www.droppen.app/?", "https://droppen.app", "/"],
      ["https://my.droppen.app/link#x", "https://droppen.app", "/link"],
      ["https://u:p@www.droppen.app/", "https://droppen.app", "/"],
      ["/link/", "https://droppen.app", "/link"],
      ["https://droppen.app/", "https://droppen.app", "/"],
      ["http://my.droppen.app/link", "https://droppen.app", "/link"],
      [null, "https://droppen.app", "/"],
      ["https://[bad", "https://droppen.app", "/"],
    ]) {
      assert.equal(checkedRedirect(location, from, path, sites), null, `${from}${path} → ${location}`);
    }
    assert.equal(checkedRedirect("https://my.droppen.app/link", "https://droppen.app", "/link", ["https://droppen.app"]), null, "a site this run does not check");
  });
  test("/index.html to / on the same site is a static host's, checked as that route", () => {
    for (const location of ["/", "https://my.droppen.app/", "https://MY.droppen.app:443/", "./"]) {
      assert.equal(indexToRoot(location, "https://my.droppen.app", "/index.html"), true, location);
    }
  });
  test("anything else from /index.html, or from another path, is not", () => {
    for (const [location, path] of [
      ["/?x=1", "/index.html"],
      ["/?", "/index.html"],
      ["https://user:pw@my.droppen.app/", "/index.html"],
      ["https://user@my.droppen.app/", "/index.html"],
      ["/#top", "/index.html"],
      ["/download", "/index.html"],
      ["/index.html/", "/index.html"],
      ["https://www.droppen.app/", "/index.html"],
      ["http://my.droppen.app/", "/index.html"],
      ["https://my.droppen.app:8443/", "/index.html"],
      [null, "/index.html"],
      ["https://[bad", "/index.html"],
      ["/", "/link"],
      ["/", "/assets/app.js"],
    ]) {
      assert.equal(indexToRoot(location, "https://my.droppen.app", path), false, `${path} → ${location}`);
    }
  });
});

describe("a page's file name on a site host", () => {
  const site = "https://www.droppen.app";
  test("redirects to the page's own address", () => {
    assert.equal(fileToPage("/download", site, "/download.html"), "/download");
    assert.equal(fileToPage("https://www.droppen.app/download", site, "/download.html"), "/download");
    assert.equal(fileToPage("/", site, "/index.html"), "/");
    assert.equal(fileToPage("/404", site, "/404.html"), "/404");
  });
  test("and nowhere else", () => {
    for (const [location, path] of [
      ["/pricing", "/download.html"],
      ["/download/", "/download.html"],
      ["/download?x=1", "/download.html"],
      ["/download#x", "/download.html"],
      ["https://my.droppen.app/download", "/download.html"],
      ["https://u@www.droppen.app/download", "/download.html"],
      ["/index", "/index.html"],
      ["/assets/app", "/assets/app.js"],
      [null, "/download.html"],
      ["https://[bad", "/download.html"],
    ]) assert.equal(fileToPage(location, site, path), null, `${path} → ${location}`);
  });
});

describe("the script policy", () => {
  const hashes = [INLINE_HASH];
  test("the hub's own policy passes", () => {
    assert.equal(scriptPolicy(HUB_CSP, hashes).ok, true);
  });
  test("script-src-elem counts like script-src", () => {
    const r = scriptPolicy("script-src 'self'; script-src-elem https://evil.example 'unsafe-inline'", hashes);
    assert.equal(r.ok, false);
    assert.match(r.note, /script-src-elem lets script elements come from https:\/\/evil\.example 'unsafe-inline'/);
  });
  test("script-src-attr counts like script-src", () => {
    const r = scriptPolicy("script-src 'self'; script-src-attr 'unsafe-inline'", hashes);
    assert.equal(r.ok, false);
    assert.match(r.note, /script-src-attr/);
  });
  test("another source in script-src or default-src fails", () => {
    assert.equal(scriptPolicy(`script-src 'self' ${INLINE_HASH} https://cdn.example`, hashes).ok, false);
    assert.equal(scriptPolicy("default-src 'self' 'unsafe-inline'", hashes).ok, false);
    assert.equal(scriptPolicy("img-src 'self'", hashes).ok, false, "no script restriction at all");
  });
  test("with several policies, one strict enough for each kind is enough", () => {
    assert.equal(scriptPolicy("script-src 'self' 'unsafe-inline', script-src 'self'", hashes).ok, true);
    assert.equal(scriptPolicy("script-src-elem 'self'; script-src-attr 'unsafe-inline', script-src-attr 'none'; script-src-elem https://x", hashes).ok, true);
    assert.equal(scriptPolicy("script-src 'self'; script-src 'unsafe-inline'", hashes).ok, true, "a repeated directive is ignored");
  });
  test("no policy at all fails", () => {
    for (const header of [null, ""]) {
      const r = scriptPolicy(header, hashes);
      assert.equal(r.ok, false);
      assert.match(r.note, /no Content-Security-Policy header/);
      assert.equal(pagePolicy(header, hashes).ok, false);
    }
  });
});

describe("the page policy", () => {
  const hashes = [INLINE_HASH];
  test("the hub's policies pass, and a local server's own framing", () => {
    assert.equal(pagePolicy(HUB_CSP, hashes).ok, true);
    const full = pagePolicy(HUB_CSP_FULL, hashes);
    assert.equal(full.ok, true, full.note);
    assert.match(full.note, /framing and plugin content limited to 'self'/);
    assert.equal(pagePolicy(`default-src 'self'; script-src 'self' ${INLINE_HASH}; frame-ancestors 'self'`, hashes).ok, true, "object-src falls back to default-src 'self'");
  });
  test("framing must be limited: no frame-ancestors, or another site in it, fails", () => {
    const none = pagePolicy(`default-src 'self'; script-src 'self' ${INLINE_HASH}; object-src 'none'`, hashes);
    assert.equal(none.ok, false);
    assert.match(none.note, /no frame-ancestors limits framing by another site/);
    const other = pagePolicy(`${HUB_CSP}`.replace("frame-ancestors 'none'", "frame-ancestors 'self' https://evil.example"), hashes);
    assert.equal(other.ok, false);
    assert.match(other.note, /frame-ancestors https:\/\/evil\.example allows framing by another site/);
    assert.equal(pagePolicy(`default-src 'self'; script-src 'self'; frame-ancestors *`, hashes).ok, false);
  });
  test("plugin content must be limited: object-src, or default-src without it", () => {
    const r = pagePolicy(`script-src 'self'; frame-ancestors 'none'`, hashes);
    assert.equal(r.ok, false);
    assert.match(r.note, /no object-src or default-src limits plugin content/);
    assert.match(pagePolicy(`default-src 'self'; script-src 'self'; frame-ancestors 'none'; object-src https:`, hashes).note, /object-src https: allows plugin content/);
  });
  test("one enforced policy strict enough is enough, here too", () => {
    assert.equal(pagePolicy(`script-src 'self'; object-src 'none', frame-ancestors 'none'`, hashes).ok, true);
    assert.equal(pagePolicy(`${HUB_CSP}, frame-ancestors *`, hashes).ok, true);
  });
  test("a script problem is still reported with the others", () => {
    const r = pagePolicy(`script-src 'self' 'unsafe-inline'`, hashes);
    assert.equal(r.ok, false);
    assert.match(r.note, /script-src lets script elements come from 'unsafe-inline'.*no frame-ancestors limits framing/);
  });
});

describe("the sandboxed plugin frame policy", () => {
  const FRAME_CSP =
    "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' blob:; style-src 'unsafe-inline' blob:; img-src blob: data:; font-src blob: data:; connect-src 'none'; frame-ancestors 'self'";

  test("the plugin frame's strict sandbox CSP passes", () => {
    assert.equal(pluginFramePolicy(FRAME_CSP).ok, true);
  });

  test("allow-same-origin, missing sandbox, network access, or loose framing fail", () => {
    assert.equal(pluginFramePolicy(null).ok, false);
    assert.equal(pluginFramePolicy(FRAME_CSP.replace("sandbox allow-scripts", "sandbox allow-scripts allow-same-origin")).ok, false);
    assert.equal(pluginFramePolicy(FRAME_CSP.replace("sandbox allow-scripts; ", "")).ok, false);
    assert.equal(pluginFramePolicy(FRAME_CSP.replace("connect-src 'none'", "connect-src 'self'")).ok, false);
    assert.equal(pluginFramePolicy(FRAME_CSP.replace("frame-ancestors 'self'", "frame-ancestors *")).ok, false);
  });
});

describe("the service worker's integrity table", () => {
  const files = [
    { path: "index.html", sha256: "a".repeat(64) },
    { path: "assets/app-1.js", sha256: "b".repeat(64) },
    { path: "assets/app-1.css", sha256: "c".repeat(64) },
    { path: "sw.js", sha256: "d".repeat(64) },
    { path: "p2p-probe.js", sha256: "e".repeat(64) },
  ];
  const sw = (assets, shell = "a".repeat(64), scripts = [INLINE_HASH]) =>
    `const PRECACHE = [];\nconst INTEGRITY = ${JSON.stringify(assets)};\nconst SHELL_SHA256 = "${shell}";\nconst SHELL_SCRIPTS = ${JSON.stringify(scripts)};\n`;
  const html = Buffer.from(`<html><head><script>${INLINE}</script><script type="module" src="/assets/app-1.js"></script></head></html>`);
  const good = { "/assets/app-1.css": "c".repeat(64), "/assets/app-1.js": "b".repeat(64) };

  test("one that lists every asset and the shell, as built, agrees (in both scripts)", () => {
    assert.deepEqual(workerProblems(workerTable(sw(good)), files, html), []);
    assert.deepEqual(manifestWorkerProblems(files, sw(good), html), []);
  });

  test("a missing, extra or different asset, or another shell, is a disagreement (in both scripts)", () => {
    const cases = [
      [{ "/assets/app-1.js": "b".repeat(64) }, undefined, /does not list \/assets\/app-1\.css/],
      [{ ...good, "/assets/evil.js": "f".repeat(64) }, undefined, /lists \/assets\/evil\.js, which/],
      [{ ...good, "/assets/app-1.js": "f".repeat(64) }, undefined, /lists \/assets\/app-1\.js as f{64}/],
      [good, "f".repeat(64), /the shell as f{64}/],
      [good, "", /the shell as \(none\)/],
    ];
    for (const [assets, shell, why] of cases) {
      const text = sw(assets, shell);
      assert.match(workerProblems(workerTable(text), files).join("\n"), why);
      assert.match(manifestWorkerProblems(files, text).join("\n"), why);
    }
  });

  test("the shell's inline scripts the worker allows must be the shell's own (in both scripts)", () => {
    for (const [scripts, why] of [
      [[], /allows the shell's inline scripts \(none\), index\.html has 'sha256-/],
      [[INLINE_HASH, "'unsafe-inline'"], /allows the shell's inline scripts 'sha256-\S+ 'unsafe-inline'/],
      [["'sha256-AAAA'"], /allows the shell's inline scripts 'sha256-AAAA'/],
    ]) {
      assert.match(workerProblems(workerTable(sw(good, undefined, scripts)), files, html).join("\n"), why);
      assert.match(manifestWorkerProblems(files, sw(good, undefined, scripts), html).join("\n"), why);
    }
    assert.equal(workerTable(sw(good).replace(/^const SHELL_SCRIPTS.*$/m, "")), null, "a table without them is none");
    assert.equal(workerTable(sw(good, undefined, [1])), null, "not a list of strings");
  });

  test("a worker with no table (an older build) has none; web-manifest.mjs refuses it", () => {
    assert.equal(workerTable("const CACHE = 1;\nconst ASSETS = [];\n"), null);
    assert.equal(workerTable('const INTEGRITY = {"/assets/a.js": 1};\nconst SHELL_SHA256 = "";\n'), null, "not a table of sha256 strings");
    assert.match(manifestWorkerProblems(files, "const ASSETS = [];\n").join(), /no integrity table/);
  });
});

describe("external scripts on a mismatched page", () => {
  const PAGE = "https://www.droppen.app/download";

  test("PAGE_ACCEPT asks for text/html as browsers do", () => {
    assert.match(PAGE_ACCEPT, /^text\/html,application\/xhtml\+xml,/);
  });

  test("finds external script URLs across quoting styles, case, protocol-relative URLs, and trailing injections", () => {
    const html = [
      "<!doctype html><html><head>",
      '<script type="module" src="/assets/app-1.js"></script>',
      `<script defer src="https://static.cloudflareinsights.com/beacon.min.js/vcd15cbe" integrity="sha512-abc" data-cf-beacon='{"token":"1"}' crossorigin="anonymous"></script>`,
      `<SCRIPT SRC='https://cdn.example/one.js?a=1&amp;b=2'></SCRIPT>`,
      `<script defer src=//cdn.example/two.js></script>`,
      "</head><body></body></html>",
      `<script src=https://trailing.example/three.js></script>`,
    ].join("");
    assert.deepEqual(externalScripts(html, PAGE), [
      "https://static.cloudflareinsights.com/beacon.min.js/vcd15cbe",
      "https://cdn.example/one.js?a=1&b=2",
      "https://cdn.example/two.js",
      "https://trailing.example/three.js",
    ]);
  });

  test("ignores same-origin scripts, data-src, and duplicates", () => {
    const html = [
      "<!doctype html><html><head>",
      '<script src="/assets/app-1.js"></script>',
      '<script src="assets/site-1.js"></script>',
      '<script src="https://www.droppen.app/p2p-probe.js"></script>',
      '<script data-src="https://data-attr.example/c.js">1</script>',
      '<script src="https://cdn.example/dup.js"></script>',
      '<script src="https://cdn.example/dup.js"></script>',
      "</head><body></body></html>",
    ].join("");
    assert.deepEqual(externalScripts(html, PAGE), ["https://cdn.example/dup.js"]);
  });

  test("stays linear on ~512 KB adversarial inputs", () => {
    const tail = '<script src="https://cdn.example/tail.js"></script>';
    const cases = [
      ["repeated <script>", "<script>".repeat(64 * 1024), []],
      ["repeated </script", "<script>" + "</script".repeat(64 * 1024), []],
      ["long whitespace after <script", "<script" + " ".repeat(512 * 1024) + ">" + tail, ["https://cdn.example/tail.js"]],
    ];
    for (const [name, html, want] of cases) {
      const start = performance.now();
      const got = externalScripts(html, PAGE);
      const elapsed = performance.now() - start;
      assert.deepEqual(got, want, name);
      assert.ok(elapsed < 1000, `${name} took ${elapsed.toFixed(1)} ms`);
    }
  });

  test("formatExternalScripts caps output at 3 scripts and truncates long URLs", () => {
    assert.equal(formatExternalScripts([]), "");
    const longUrl = `https://cdn.example/${"a".repeat(300)}.js`;
    const formatted = formatExternalScripts([
      longUrl,
      "https://cdn.example/2.js",
      "https://cdn.example/3.js",
      "https://cdn.example/4.js",
      "https://cdn.example/5.js",
    ]);
    assert.equal(
      formatted,
      `; unexpected external <script>: ${longUrl.slice(0, 199)}…, https://cdn.example/2.js, https://cdn.example/3.js (and 2 more)`,
    );
  });
});

// ------------------------------------------------------------- end to end

const root = mkdtempSync(join(tmpdir(), "verify-web-test-"));
after(() => rmSync(root, { recursive: true, force: true }));
const sha = (text) => createHash("sha256").update(text).digest("hex");
const SHELL = `<!doctype html><html><head><title>Droppen</title><script>${INLINE}</script></head><body><script type="module" src="/assets/app-1.js"></script></body></html>`;

/**
 * A build in `root/<name>`: its shell, one asset, the p2p probe, and a
 * `sw.js` whose integrity table is right — or `table(assets, shell, scripts)`
 * makes another (`null`: a worker with no table) — and its manifest
 * (`<name>.json`).
 */
function makeBuild(name, table = (assets, shell, scripts) => ({ assets, shell, scripts })) {
  const dist = join(root, name);
  mkdirSync(join(dist, "assets"), { recursive: true });
  const APP = "console.log('the app')";
  writeFileSync(join(dist, "index.html"), SHELL);
  writeFileSync(join(dist, "assets", "app-1.js"), APP);
  writeFileSync(join(dist, "p2p-probe.html"), '<!doctype html><script src="/p2p-probe.js"></script>');
  writeFileSync(join(dist, "p2p-probe.js"), "probe()");
  const t = table({ "/assets/app-1.js": sha(APP) }, sha(SHELL), [INLINE_HASH]);
  writeFileSync(
    join(dist, "sw.js"),
    t === null
      ? `const CACHE = "x";\nconst ASSETS = [];\n`
      : `const CACHE = "x";\nconst PRECACHE = [];\nconst INTEGRITY = ${JSON.stringify(t.assets)};\nconst SHELL_SHA256 = ${JSON.stringify(t.shell)};\nconst SHELL_SCRIPTS = ${JSON.stringify(t.scripts ?? [INLINE_HASH])};\n`,
  );
  const files = filesOf(dist);
  const manifest = { format: FORMAT, commit: "0123abc", ref: "refs/tags/v9.9.9", digest: digestOf(files), files };
  const manifestFile = join(root, `${name}.json`);
  writeFileSync(manifestFile, JSON.stringify(manifest));
  return { dist, files, manifest, manifestFile };
}

const build = makeBuild("dist");
const { dist, files, manifest, manifestFile } = build;

/**
 * A hub that serves a build (`dist` by default) the way a hub serving the app does.
 * `marker`: the origin written into the shell (`self` for the site's own);
 * `markerName`: the marker's name (default `droppen-hub`; `rh-hub` reads as one from a hub not yet updated);
 * `csp(path)`: the policy header (`null`: none; a list: one header line each;
 * `{reportOnly}`: only a Content-Security-Policy-Report-Only header);
 * `redirect(path)`: a redirect there instead (`null`: none), with `redirectStatus`
 * (default `308`); `page(path)`: another body for the shell there (`null`: the
 * build's, marked); `worker(req)`:
 * another `/sw.js` (`null`: the build's); `buildInfo`: the body of
 * `/.well-known/droppen-build` (`null`: a 404; default: the build it serves).
 */
function fakeHub({ marker = "self", markerName = "droppen-hub", csp = () => HUB_CSP, serves = build, redirect = () => null, redirectStatus = 308, page = () => null, worker = () => null, missing = () => false, buildInfo, onRequest } = {}) {
  const server = createServer((req, res) => {
    const path = new URL(req.url, "http://x").pathname.slice(1);
    onRequest?.(`/${path}`, req);
    if (missing(`/${path}`, req)) {
      res.statusCode = 404;
      return res.end("not found");
    }
    const sw = path === "sw.js" ? worker(req) : null;
    if (sw !== null) {
      res.setHeader("content-type", "text/javascript");
      return res.end(sw);
    }
    const location = redirect(`/${path}`, req);
    if (location) {
      res.writeHead(redirectStatus, { location });
      return res.end();
    }
    if (path === ".well-known/droppen-build") {
      if (buildInfo === null) {
        res.statusCode = 404;
        return res.end("not found");
      }
      res.setHeader("content-type", "application/json");
      return res.end(buildInfo ?? JSON.stringify({ commit: "0123abc", web: { digest: serves.manifest.digest, files: serves.files.length } }));
    }
    const file = serves.files.find((f) => f.path === path && path !== "index.html");
    const policy = csp(`/${path}`);
    if (policy?.reportOnly) res.setHeader("content-security-policy-report-only", policy.reportOnly);
    else if (policy !== null) res.setHeader("content-security-policy", policy);
    const other = page(`/${path}`, req);
    if (other !== null) return res.end(other);
    if (file) return res.end(readFileSync(join(serves.dist, file.path)));
    if (path.startsWith("assets/")) {
      res.statusCode = 404;
      return res.end("not found");
    }
    const origin = marker === "self" ? `ws://${req.headers.host}` : marker;
    res.end(SHELL.replace("<head>", `<head><meta name="${markerName}" content="${origin}" />`));
  });
  return listen(server);
}

/**
 * What release.yml attaches to the signer repository's release: the manifest
 * CI built (the same files and digest as the release's, other bytes: it also
 * names the repository and the build time) and a bundle that signs it. The
 * stand-in `gh` below accepts a bundle only for the bytes, repository,
 * workflow and tag it names, as the real one checks them.
 */
const signedManifest = Buffer.from(JSON.stringify({ ...manifest, repository: "s/r", source_date_epoch: 1700000000 }));
const sha256Hex = (bytes) => createHash("sha256").update(bytes).digest("hex");
const bundleFor = (bytes, repo = "s/r") =>
  JSON.stringify({ subject: sha256Hex(bytes), repo, workflow: `${repo}/.github/workflows/release.yml`, ref: "refs/tags/v9.9.9" });
/** Another build's manifest under the same tag. */
const otherManifest = (() => {
  const files2 = [...files, { path: "extra.js", size: 1, sha256: "0".repeat(64) }];
  return Buffer.from(JSON.stringify({ ...manifest, digest: digestOf(files2), files: files2 }));
})();

/** How often a test run asked each repository for its latest release. */
const latestAsked = new Map();

/**
 * A GitHub with one release in o/r whose manifest is ours and no Sigstore
 * bundle; u/r, whose latest release v9.9.10 has another build and whose
 * v9.9.9 has ours; m/r, whose latest release has no manifest; and signer
 * repositories with a release of the same tag:
 *   s/r  the signed manifest and its bundle;
 *   x/r  the signed manifest and a bundle over other bytes (the release's own manifest);
 *   d/r  another build's manifest, signed;
 *   e/r  an error (HTTP 500) for anything;
 *   anything else: nothing (404).
 */
function fakeGitHub() {
  const release = (tag_name, assets = ["web-manifest.json"]) => ({ tag_name, draft: false, assets: assets.map((name) => ({ name })) });
  const releases = {
    "o/r": [release("v9.9.9")],
    "u/r": [release("v9.9.10"), release("v9.9.9")],
    "m/r": [release("v9.9.11", ["SHA256SUMS"]), release("v9.9.9")],
  };
  const server = createServer((req, res) => {
    const api = /^\/repos\/(\w\/r)\/releases(\/latest|\?per_page=\d+)$/.exec(req.url);
    if (api && releases[api[1]]) {
      res.setHeader("content-type", "application/json");
      if (api[2] !== "/latest") return res.end(JSON.stringify(releases[api[1]]));
      latestAsked.set(api[1], (latestAsked.get(api[1]) ?? 0) + 1);
      return res.end(JSON.stringify(releases[api[1]][0]));
    }
    if (/^\/[oum]\/r\/releases\/download\/v9\.9\.9\/web-manifest\.json$/.test(req.url)) return res.end(JSON.stringify(manifest));
    if (req.url === "/u/r/releases/download/v9.9.10/web-manifest.json") return res.end(otherManifest);
    const signer = /^\/([sxde])\/r\/releases\/download\/v9\.9\.9\/(web-manifest\.json|web-manifest\.sigstore\.json)$/.exec(req.url);
    if (signer) {
      const [, who, asset] = signer;
      if (who === "e") {
        res.statusCode = 500;
        return res.end("oops");
      }
      const signed = who === "d" ? otherManifest : signedManifest;
      if (asset === "web-manifest.json") return res.end(signed);
      return res.end(bundleFor(who === "x" ? Buffer.from(JSON.stringify(manifest)) : signed, `${who}/r`));
    }
    res.statusCode = 404;
    res.end("not found");
  });
  return listen(server);
}

/**
 * A stand-in `gh` on PATH: `--version` answers; `attestation verify <file>
 * --bundle <b> --repo <r> --signer-workflow <w> --source-ref <ref>` passes
 * only when the bundle names the file's sha256 and that repository, workflow
 * and tag. It records the bytes it was asked about.
 */
function standInGh(dir) {
  const js = join(dir, "gh.mjs");
  writeFileSync(
    js,
    `import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
const args = process.argv.slice(2);
if (args[0] === "--version") process.exit(0);
const flag = (name) => args[args.indexOf(name) + 1];
const file = readFileSync(args[2]);
writeFileSync(process.env.GH_SEEN, file);
const b = JSON.parse(readFileSync(flag("--bundle"), "utf8"));
const subject = createHash("sha256").update(file).digest("hex");
if (b.subject !== subject) { console.error("verification failed: the bundle signs other bytes"); process.exit(1); }
if (b.repo !== flag("--repo") || b.workflow !== flag("--signer-workflow") || b.ref !== flag("--source-ref")) { console.error("verification failed: another signer"); process.exit(1); }
`,
  );
  writeFileSync(join(dir, "gh"), `#!/bin/sh\nexec "${process.execPath}" "${js}" "$@"\n`, { mode: 0o755 });
  return { PATH: `${dir}:${process.env.PATH}`, GH_SEEN: join(dir, "seen") };
}

function listen(server) {
  return new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve({ server, url: `http://127.0.0.1:${server.address().port}` })));
}

/** Run the CLI; `{code, out}`. Asynchronous: the fake servers live in this process. */
function verify(args, env = {}) {
  return new Promise((resolve) => {
    execFile(process.execPath, [script, ...args], { env: { ...process.env, ...env } }, (error, stdout, stderr) =>
      resolve({ code: error ? error.code : 0, out: stdout + stderr }),
    );
  });
}

describe("verify-web.mjs against a hub", () => {
  const servers = [];
  const hub = async (options) => {
    const s = await fakeHub(options);
    servers.push(s.server);
    return s.url;
  };
  let github;
  before(async () => {
    const s = await fakeGitHub();
    servers.push(s.server);
    github = s.url;
  });
  after(() => {
    for (const s of servers) s.close();
  });

  test("a cloud build is the attested build still: its marker is stripped and its extra files are ignored", async () => {
    // The cloud dist from the same source: the attested files, the marker in
    // the shell, and the static host's two extra files. It never answers
    // `/.well-known/droppen-build` (the hub owns that), so the verifier must
    // fall back to the manifest it was given.
    const cloudDist = join(root, "cloud-dist");
    cpSync(dist, cloudDist, { recursive: true });
    writeFileSync(join(cloudDist, "index.html"), SHELL.replace("<head>", '<head><meta name="droppen-hub" content="wss://api.droppen.app" />'));
    writeFileSync(join(cloudDist, "_headers"), "/*\n  Content-Security-Policy: default-src 'self'\n");
    mkdirSync(join(cloudDist, ".well-known"), { recursive: true });
    writeFileSync(
      join(cloudDist, HOSTS_PATH),
      JSON.stringify({ origin: "wss://api.droppen.app", app: "https://my.droppen.app", site: "https://www.droppen.app" }),
    );
    const site = await hub({ serves: { dist: cloudDist, files: filesOf(cloudDist), manifest }, marker: "wss://api.droppen.app", csp: () => CLOUD_APP_CSP, buildInfo: null });
    const r = await verify(["--site", site, "--manifest", manifestFile, "--hub-origin", "wss://api.droppen.app"]);
    assert.equal(r.code, 0, r.out);
    assert.match(r.out, /PASS/);
    assert.match(r.out, /marker: +droppen-hub wss:\/\/api\.droppen\.app/);
    assert.match(r.out, /files: +\d+ of \d+ match/, "every attested file, and the shell at every route");
  });

  test("a shell still carrying the rh-hub marker is accepted for one release", async () => {
    const site = await hub({ markerName: "rh-hub" });
    const r = await verify(["--site", site, "--manifest", manifestFile]);
    assert.equal(r.code, 0, r.out);
    assert.match(r.out, /marker: +rh-hub ws:\/\/127\.0\.0\.1:\d+/);
  });

  test("the attested build with its own marker passes", async () => {
    const site = await hub();
    const r = await verify(["--site", site, "--manifest", manifestFile]);
    assert.equal(r.code, 0, r.out);
    assert.match(r.out, /PASS/);
    assert.match(r.out, /worker: +sw\.js lists 1 assets and the shell, as the manifest has them/);
  });

  test("a host that injects a third-party script only when Accept names text/html fails, naming page and script URL; clean passes", async () => {
    const BEACON = "https://static.cloudflareinsights.com/beacon.min.js/vcd15cbe";
    const TAG = `<script defer src="${BEACON}" data-cf-beacon='{"token":"x"}' crossorigin="anonymous"></script>`;
    const seenAccept = new Map();
    const record = (path, req) => seenAccept.set(path, String(req.headers.accept ?? ""));
    const injected = await hub({
      onRequest: record,
      page: (path, req) => {
        if (!String(req.headers.accept ?? "").includes("text/html")) return null;
        if (path === "/p2p-probe.html") return `${readFileSync(join(dist, "p2p-probe.html"), "utf8")}${TAG}`;
        if (path === "/" || path === "/signin") {
          const origin = `ws://${req.headers.host}`;
          return SHELL.replace("<head>", `<head><meta name="droppen-hub" content="${origin}" />`).replace("</body>", `${TAG}</body>`);
        }
        return null;
      },
    });
    const fail = await verify(["--site", injected, "--manifest", manifestFile]);
    assert.equal(fail.code, 1, fail.out);
    for (const p of ["/", "/signin", "/p2p-probe.html"]) {
      assert.match(fail.out, new RegExp(`- ${escapeRegExp(p)}: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[^\\n]*unexpected external <script>: ${escapeRegExp(BEACON)}`));
    }
    for (const p of ["/", "/index.html", "/signin", "/p2p-probe.html"]) {
      assert.match(seenAccept.get(p) ?? "", /text\/html/, `${p} must be requested with browser Accept`);
    }
    for (const p of ["/.well-known/droppen-build", "/assets/app-1.js", "/p2p-probe.js", "/sw.js"]) {
      assert.doesNotMatch(seenAccept.get(p) ?? "", /text\/html/, `${p} must not be requested as text/html`);
    }
    const clean = await verify(["--site", await hub(), "--manifest", manifestFile]);
    assert.equal(clean.code, 0, clean.out);
  });

  test("an attested worker whose integrity table disagrees with the manifest fails", async () => {
    const odd = makeBuild("odd", (assets, shell) => ({ assets: { ...assets, "/assets/vendor-old.js": "f".repeat(64) }, shell }));
    const site = await hub({ serves: odd });
    const r = await verify(["--site", site, "--manifest", odd.manifestFile]);
    assert.equal(r.code, 1, r.out);
    assert.match(r.out, /sw\.js lists \/assets\/vendor-old\.js, which the manifest does not/);
  });

  test("an attested worker with no integrity table fails: its cache would be served unchecked", async () => {
    const old = makeBuild("old-worker", () => null);
    const site = await hub({ serves: old });
    const r = await verify(["--site", site, "--manifest", old.manifestFile]);
    assert.equal(r.code, 1, r.out);
    assert.match(r.out, /sw\.js has no integrity table: the service worker would serve whatever is in the browser's cache, unchecked/);
  });

  test("an attested worker that allows other inline scripts than the shell's fails", async () => {
    const odd = makeBuild("odd-scripts", (assets, shell) => ({ assets, shell, scripts: [INLINE_HASH, "'sha256-AAAA'"] }));
    const site = await hub({ serves: odd });
    const r = await verify(["--site", site, "--manifest", odd.manifestFile]);
    assert.equal(r.code, 1, r.out);
    assert.match(r.out, /sw\.js allows the shell's inline scripts/);
  });

  test("web-manifest.mjs writes no manifest for such a build, and --check reports it", async () => {
    const odd = makeBuild("odd-shell", (assets) => ({ assets, shell: "f".repeat(64) }));
    const run = (args) =>
      new Promise((resolve) => execFile(process.execPath, [manifestScript, ...args], (error, stdout, stderr) => resolve({ code: error ? error.code : 0, out: stdout + stderr })));
    const write = await run([odd.dist]);
    assert.equal(write.code, 2, write.out);
    assert.match(write.out, /integrity table does not match the build:\n +sw\.js has the shell as f{64}, index\.html is [0-9a-f]{64}/);
    const check = await run([odd.dist, "--check", odd.manifestFile]);
    assert.equal(check.code, 1, check.out);
    assert.match(check.out, /worker +sw\.js has the shell as f{64}/);
    const fine = await run([dist, "--check", manifestFile]);
    assert.equal(fine.code, 0, fine.out);
  });

  test("a byte-identical page pointed at another hub fails", async () => {
    const site = await hub({ marker: "wss://evil.example" });
    const r = await verify(["--site", site, "--manifest", manifestFile]);
    assert.equal(r.code, 1, r.out);
    assert.match(r.out, /pointed at the hub wss:\/\/evil\.example/);
  });

  test("another hub origin passes only when named with --hub-origin", async () => {
    const site = await hub({ marker: "wss://hub.example" });
    const r = await verify(["--site", site, "--manifest", manifestFile, "--hub-origin", "wss://hub.example"]);
    assert.equal(r.code, 0, r.out);
  });

  test("the policy is checked on every page, not only /", async () => {
    for (const bad of ["/link", "/signin", "/p2p-probe.html"]) {
      const site = await hub({ csp: (path) => (path === bad ? `${HUB_CSP}; script-src-elem 'self' https://evil.example` : HUB_CSP) });
      const r = await verify(["--site", site, "--manifest", manifestFile]);
      assert.equal(r.code, 1, `${bad}: ${r.out}`);
      assert.match(r.out, new RegExp(`${bad.replace(".", "\\.")}: Content-Security-Policy: script-src-elem`));
    }
  });

  test("a page without a policy, or one that lets another site frame it, fails", async () => {
    for (const [csp, why] of [
      [(path) => (path === "/signin" ? null : HUB_CSP), /\/signin: Content-Security-Policy: no Content-Security-Policy header/],
      [() => null, /\/: Content-Security-Policy: no Content-Security-Policy header/],
      [() => HUB_CSP.replace("; frame-ancestors 'none'", ""), /\/link: Content-Security-Policy: no frame-ancestors limits framing by another site/],
    ]) {
      const site = await hub({ csp });
      const r = await verify(["--site", site, "--manifest", manifestFile]);
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, why);
    }
    const full = await verify(["--site", await hub({ csp: () => HUB_CSP_FULL }), "--manifest", manifestFile]);
    assert.equal(full.code, 0, full.out);
  });

  test("a policy sent only as Content-Security-Policy-Report-Only enforces nothing, and fails", async () => {
    const r = await verify(["--site", await hub({ csp: () => ({ reportOnly: HUB_CSP_FULL }) }), "--manifest", manifestFile]);
    assert.equal(r.code, 1, r.out);
    assert.match(r.out, /\/: Content-Security-Policy: no Content-Security-Policy header/);
  });

  test("two Content-Security-Policy header lines are two policies, each enforced", async () => {
    const scripts = `default-src 'self'; script-src 'self' ${INLINE_HASH}`;
    const both = await verify(["--site", await hub({ csp: () => [scripts, "frame-ancestors 'none'; object-src 'none'"] }), "--manifest", manifestFile]);
    assert.equal(both.code, 0, both.out);
    const neither = await verify(["--site", await hub({ csp: () => [scripts, "object-src 'none'"] }), "--manifest", manifestFile]);
    assert.equal(neither.code, 1, neither.out);
    assert.match(neither.out, /no frame-ancestors limits framing by another site/);
    const loose = await verify(["--site", await hub({ csp: () => ["frame-ancestors 'none'; object-src 'none'", "script-src 'self' 'unsafe-inline'"] }), "--manifest", manifestFile]);
    assert.equal(loose.code, 1, loose.out);
    assert.match(loose.out, /script-src lets script elements come from 'unsafe-inline'/);
  });

  test("both scripts run when started through a symlink (macOS /tmp is one)", async () => {
    const links = mkdtempSync(join(tmpdir(), "verify-web-links-"));
    try {
      for (const name of ["verify-web.mjs", "web-manifest.mjs"]) {
        const target = name === "verify-web.mjs" ? script : fileURLToPath(new URL(`./${name}`, import.meta.url));
        symlinkSync(target, join(links, name));
        const r = await new Promise((resolve) =>
          execFile(process.execPath, [join(links, name), "--help"], (error, stdout) => resolve({ code: error ? error.code : 0, out: stdout })),
        );
        assert.equal(r.code, 0, name);
        assert.match(r.out, /usage|Check that a site/, `${name} printed nothing: its entry check missed`);
      }
    } finally {
      rmSync(links, { recursive: true, force: true });
    }
  });

  describe("a static host that answers /index.html with /", () => {
    test("passes when / serves the attested shell there, which the worker's table is checked against", async () => {
      const site = await hub({ redirect: (p) => (p === "/index.html" ? "/" : null) });
      const r = await verify(["--site", site, "--manifest", manifestFile]);
      assert.equal(r.code, 0, r.out);
      assert.match(r.out, /files: +(\d+) of \1 match/);
      assert.match(r.out, /note: +\/index\.html redirects to \/ on this site, which serves the attested shell/);
      assert.match(r.out, /worker: +sw\.js lists \d+ assets and the shell, as the manifest has them/);
    });
    test("fails when / does not serve the attested shell there", async () => {
      const cases = [
        [(p) => (p === "/index.html" ? "/" : p === "/" ? "https://evil.example/" : null), {}],
        [(p) => (p === "/index.html" ? "/" : null), { marker: "ws://127.0.0.1:1" }],
        [(p) => (p === "/index.html" ? "/" : null), { page: (p) => (p === "/" ? "<!doctype html><html><head></head><body>not the shell</body></html>" : null) }],
      ];
      for (const [redirect, overrides] of cases) {
        const site = await hub({ redirect, ...overrides });
        const r = await verify(["--site", site, "--manifest", manifestFile]);
        assert.equal(r.code, 1, r.out);
        assert.match(r.out, /\/index\.html: redirects to \/ on this site, which does not serve the attested shell/);
      }
    });
    test("a 3xx browsers do not follow is no redirect: they show its body", async () => {
      for (const status of [300, 304]) {
        const site = await hub({ redirect: (p) => (p === "/index.html" ? "/" : null), redirectStatus: status });
        const r = await verify(["--site", site, "--manifest", manifestFile]);
        assert.equal(r.code, 1, r.out);
        assert.match(r.out, new RegExp(`/index\\.html: .*HTTP ${status} → / \\(a status browsers do not follow`));
      }
    });
    test("another redirect of /index.html still fails", async () => {
      const site = await hub({ redirect: (p) => (p === "/index.html" ? "/download" : null) });
      const r = await verify(["--site", site, "--manifest", manifestFile]);
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, /\/index\.html: .*HTTP 308 → \/download \(not the same path on another site this run checks\)/);
    });
  });

  describe("droppen.app's three hosts", () => {
    // As the hub serves them once the app moved: my. holds the app; www. the
    // site, sending app paths to my.; the apex sends the site's paths to www.,
    // the app's own to my. (or shows its interstitial, the shell), and
    // retires the worker. Each host is a port of its own on 127.0.0.1.
    const site = new Set(["/", "/security", "/download"]);
    const app = new Set(["/link", "/signin", "/sessions", "/move"]);
    const hosts = {};
    const to = (name, path) => `${hosts[name]}${path}`;
    const hostsUp = async (overrides = {}) => {
      hosts.my = await hub({ redirect: (p) => (["/security", "/download"].includes(p) ? to("www", p) : null), ...overrides.my });
      hosts.www = await hub({ redirect: (p) => (app.has(p) ? to("my", p) : null), worker: () => RETIRING_WORKER, ...overrides.www });
      hosts.apex = await hub({ redirect: (p) => (site.has(p) ? to("www", p) : null), worker: () => RETIRING_WORKER, ...overrides.apex });
      return [hosts.my, hosts.www, hosts.apex];
    };
    const sites = (urls) => urls.flatMap((u) => ["--site", u]);

    test("each passes on its own: own marker, own policy, redirects to the others checked there, the retiring worker", async () => {
      const urls = await hostsUp();
      const r = await verify([...sites(urls), "--manifest", manifestFile]);
      assert.equal(r.code, 0, r.out);
      assert.equal(r.out.match(/^PASS: /gm)?.length, 3, r.out);
      for (const u of urls) assert.match(r.out, new RegExp(`marker: +droppen-hub ${escapeRegExp(siteHubOrigin(u))}$`, "m"));
      assert.match(r.out, new RegExp(`files: +\\d+ of \\d+ match, 4 redirect to ${escapeRegExp(hosts.my)}, checked there`));
      assert.match(r.out, /\/sw\.js is the retiring worker/);
      assert.match(r.out, /summary:\n +PASS +http:\/\/127\.0\.0\.1:\d+\n +PASS/);
    });

    test("one host's policy, worker or marker fails that host, and the run", async () => {
      const cases = [
        [{ www: { csp: (p) => (p === "/security" ? `${HUB_CSP}; script-src-elem 'self' https://evil.example` : HUB_CSP) } }, "www", /\/security: Content-Security-Policy: script-src-elem/],
        [{ apex: { worker: () => "self.addEventListener('fetch', () => {});\n" } }, "apex", /\/sw\.js: sha256 [0-9a-f]{64}, attested/],
        [{ apex: { worker: (req) => (req.headers["service-worker"] === "script" ? "evil()\n" : RETIRING_WORKER) } }, "apex", /\/sw\.js \(Service-Worker: script\): sha256/],
        [{ www: { marker: "ws://127.0.0.1:1" } }, "www", /pointed at the hub ws:\/\/127\.0\.0\.1:1,/],
      ];
      for (const [overrides, bad, why] of cases) {
        const urls = await hostsUp(overrides);
        const r = await verify([...sites(urls), "--manifest", manifestFile]);
        assert.equal(r.code, 1, r.out);
        assert.match(r.out, why);
        assert.match(r.out, new RegExp(`FAIL: ${escapeRegExp(hosts[bad])} does not serve`));
        assert.equal(r.out.match(/^PASS: /gm)?.length, 2, r.out);
      }
    });

    test("a host that sends everything on to another of the run passes through it", async () => {
      hosts.apex = await hub();
      const www = await hub({ redirect: (p) => to("apex", p) });
      const r = await verify(["--site", www, "--site", hosts.apex, "--manifest", manifestFile]);
      assert.equal(r.code, 0, r.out);
      assert.match(r.out, new RegExp(`droppen-build redirects to ${escapeRegExp(hosts.apex)}: the build that one serves`));
      assert.match(r.out, new RegExp(`files: +0 of 13 match, 13 redirect to ${escapeRegExp(hosts.apex)}, checked there`));
      const alone = await verify(["--site", www, "--manifest", manifestFile]);
      assert.equal(alone.code, 1, alone.out);
    });

    test("a redirect to a host the run does not check, or to another path, fails", async () => {
      const urls = await hostsUp();
      const alone = await verify(["--site", hosts.apex, "--manifest", manifestFile]);
      assert.equal(alone.code, 1, alone.out);
      assert.match(alone.out, /\/: .*HTTP 308 → .*\/ \(not the same path on another site this run checks\)/);
      const elsewhere = await hostsUp({ apex: { redirect: (p) => (p === "/" ? to("www", "/download") : null) } });
      const r = await verify([...sites(elsewhere), "--manifest", manifestFile]);
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, /\/: .*HTTP 308 → .*\/download \(not the same path/);
      assert.ok(urls.length === 3);
    });

    test("a 3xx browsers do not follow fails even to the same path on another site of the run", async () => {
      const urls = await hostsUp({ www: { redirectStatus: 300 } });
      const r = await verify([...sites(urls), "--manifest", manifestFile]);
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, /\/link: .*HTTP 300 → .*\/link \(a status browsers do not follow/);
      assert.match(r.out, new RegExp(`FAIL: ${escapeRegExp(hosts.www)} does not serve`));
    });

    test("all three against the latest release: asked for once, each passes", async () => {
      const urls = await hostsUp();
      latestAsked.delete("o/r");
      const r = await verify([...sites(urls), "--repo", "o/r", "--allow-unattested"], { DROPPEN_VERIFY_GITHUB_API: github, DROPPEN_VERIFY_GITHUB: github });
      assert.equal(r.code, 0, r.out);
      assert.equal(r.out.match(/^PASS: .* byte-identical to release v9\.9\.9 of o\/r/gm)?.length, 3, r.out);
      assert.equal(latestAsked.get("o/r"), 1, "the latest release is looked up once a run");
    });

    test("a host that cannot be reached is not checked; the others are", async () => {
      const up = await hub();
      const closed = await new Promise((resolve) => {
        const probe = createServer().listen(0, "127.0.0.1", () => {
          const url = `http://127.0.0.1:${probe.address().port}`;
          probe.close(() => resolve(url));
        });
      });
      const r = await verify([...sites([up, closed]), "--manifest", manifestFile]);
      assert.equal(r.code, 2, r.out);
      assert.match(r.out, new RegExp(`could not check ${escapeRegExp(closed)}: `));
      assert.match(r.out, new RegExp(`summary:\\n +PASS +${escapeRegExp(up)}\\n +could not check +${escapeRegExp(closed)}`));
    });
  });

  test("releases come from getdroppen/droppen unless --repo names another", async () => {
    const site = await hub();
    const env = { DROPPEN_VERIFY_GITHUB_API: github, DROPPEN_VERIFY_GITHUB: github };
    // The fake GitHub does not know it: the default repository is asked, and is not there.
    const r = await verify(["--site", site], env);
    assert.equal(r.code, 2, r.out);
    assert.match(r.out, /\/repos\/getdroppen\/droppen\/releases\/latest: HTTP 404/);
  });

  describe("by default, the latest release", () => {
    const env = () => ({ DROPPEN_VERIFY_GITHUB_API: github, DROPPEN_VERIFY_GITHUB: github });

    test("a site serving the latest release's build passes", async () => {
      const r = await verify(["--site", await hub(), "--repo", "o/r", "--allow-unattested"], env());
      assert.equal(r.code, 0, r.out);
      assert.match(r.out, /manifest: +release v9\.9\.9 of o\/r/);
      assert.doesNotMatch(r.out, /not the latest/);
    });

    test("a site serving an earlier release's build fails, naming both", async () => {
      const r = await verify(["--site", await hub(), "--repo", "u/r", "--allow-unattested"], env());
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, /release v9\.9\.9 of u\/r has sha256:[0-9a-f]{64}; the latest release is v9\.9\.10/);
      assert.match(r.out, /FAIL: .* serves the web app of release v9\.9\.9, not that of the latest release v9\.9\.10\. To check it against v9\.9\.9 anyway, pass --allow-older/);
    });

    test("--allow-older checks it against that release, and says so", async () => {
      const r = await verify(["--site", await hub(), "--repo", "u/r", "--allow-unattested", "--allow-older"], env());
      assert.equal(r.code, 0, r.out);
      assert.match(r.out, /manifest: +release v9\.9\.9 of u\/r/);
      assert.match(r.out, /note: +release v9\.9\.9 is not the latest release, v9\.9\.10: checked against it because of --allow-older/);
      assert.match(r.out, /PASS: .* byte-identical to release v9\.9\.9 of u\/r \(not the latest release, v9\.9\.10\)/);
    });

    test("--release names the release to check against, latest or not", async () => {
      const r = await verify(["--site", await hub(), "--repo", "u/r", "--allow-unattested", "--release", "v9.9.9"], env());
      assert.equal(r.code, 0, r.out);
      const latest = await verify(["--site", await hub(), "--repo", "u/r", "--allow-unattested", "--release", "v9.9.10"], env());
      assert.equal(latest.code, 1, latest.out);
      assert.match(latest.out, /the site says it serves sha256:[0-9a-f]{64}, not the manifest's/);
      const both = await verify(["--repo", "u/r", "--release", "v9.9.9", "--allow-older"], env());
      assert.equal(both.code, 2, both.out);
      assert.match(both.out, /--allow-older goes with the check against the latest release/);
    });

    test("a latest release without a web manifest cannot be checked against", async () => {
      const r = await verify(["--site", await hub(), "--repo", "m/r", "--allow-unattested"], env());
      assert.equal(r.code, 2, r.out);
      assert.match(r.out, /the latest release of m\/r, v9\.9\.11, has no web-manifest\.json; name a release with --release/);
    });

    test("a site that does not say which build it serves is compared with the latest release", async () => {
      for (const buildInfo of [null, "not json{", JSON.stringify({ commit: null, web: { digest: "sha256:nope" } }), JSON.stringify([])]) {
        const r = await verify(["--site", await hub({ buildInfo }), "--repo", "u/r", "--allow-unattested"], env());
        assert.equal(r.code, 1, `${buildInfo}: ${r.out}`);
        assert.match(r.out, /serves: +\(not reported\)/);
        assert.match(r.out, /note: +the site does not say which build it serves: its files are compared with the latest release's/);
        assert.match(r.out, /manifest: +release v9\.9\.10 of u\/r/);
        assert.match(r.out, /FAIL: .* does not serve the attested build/);
      }
      const r = await verify(["--site", await hub({ buildInfo: "not json{" }), "--repo", "o/r", "--allow-unattested"], env());
      assert.equal(r.code, 0, r.out);
      assert.match(r.out, /droppen-build: .*not JSON/);
      assert.match(r.out, /PASS: .* byte-identical to release v9\.9\.9 of o\/r/);
      const quiet = await verify(["--site", await hub({ buildInfo: null }), "--repo", "o/r", "--allow-unattested"], env());
      assert.equal(quiet.code, 0, quiet.out);
    });

    test("a build no release has fails as before", async () => {
      const unreleased = makeBuild("unreleased");
      writeFileSync(join(unreleased.dist, "extra.txt"), "x");
      const files2 = filesOf(unreleased.dist);
      const serves = { ...unreleased, files: files2, manifest: { ...unreleased.manifest, digest: digestOf(files2), files: files2 } };
      const r = await verify(["--site", await hub({ serves }), "--repo", "u/r", "--allow-unattested", "--allow-older"], env());
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, /neither the latest release v9\.9\.10 nor any of the last 30 releases of u\/r has sha256:/);
      assert.match(r.out, /serves a build no release attests/);
    });
  });

  test("--signer-repo must be OWNER/NAME", async () => {
    const r = await verify(["--signer-repo", "not a repo"]);
    assert.equal(r.code, 2, r.out);
    assert.match(r.out, /--signer-repo must be OWNER\/NAME/);
  });

  test("a release manifest must be attested unless --allow-unattested", async () => {
    const site = await hub();
    const env = { DROPPEN_VERIFY_GITHUB_API: github, DROPPEN_VERIFY_GITHUB: github };
    const strict = await verify(["--site", site, "--repo", "o/r"], env);
    assert.equal(strict.code, 1, strict.out);
    assert.match(strict.out, /attestation not checked: no Sigstore bundle published with this release, nor a signed manifest with getdroppen\/droppen's release v9\.9\.9 \(--allow-unattested accepts that\)/);
    const lax = await verify(["--site", site, "--repo", "o/r", "--allow-unattested"], env);
    assert.equal(lax.code, 0, lax.out);
    assert.match(lax.out, /release v9\.9\.9 of o\/r/);
  });

  describe("a release without a bundle of its own is checked through the signer repository's release of the tag", () => {
    let bin, env;
    before(() => {
      bin = mkdtempSync(join(tmpdir(), "verify-web-gh-"));
      env = { DROPPEN_VERIFY_GITHUB_API: github, DROPPEN_VERIFY_GITHUB: github, ...standInGh(bin) };
    });
    after(() => rmSync(bin, { recursive: true, force: true }));
    const run = async (signer, ...more) => verify(["--site", await hub(), "--repo", "o/r", "--signer-repo", signer, ...more], env);

    test("its signed manifest and that manifest's bundle pass", async () => {
      const r = await run("s/r");
      assert.equal(r.code, 0, r.out);
      assert.match(r.out, /manifest: +release v9\.9\.9 of s\/r, the signed manifest of release v9\.9\.9 of o\/r/);
      assert.match(r.out, /verified: built by s\/r\/\.github\/workflows\/release\.yml at v9\.9\.9/);
      assert.deepEqual(readFileSync(env.GH_SEEN), signedManifest, "the signed bytes are what gh checks, not the release's own manifest");
    });

    test("a bundle over other bytes fails, --allow-unattested or not", async () => {
      for (const more of [[], ["--allow-unattested"]]) {
        const r = await run("x/r", ...more);
        assert.equal(r.code, 1, r.out);
        assert.match(r.out, /attestation FAILED: verification failed: the bundle signs other bytes/);
      }
    });

    test("a signed manifest of another build under the tag fails, --allow-unattested or not", async () => {
      for (const more of [[], ["--allow-unattested"]]) {
        const r = await run("d/r", ...more);
        assert.equal(r.code, 1, r.out);
        assert.match(r.out, /the signed manifest of d\/r's release v9\.9\.9 is sha256:[0-9a-f]{64}, not the release's sha256:/);
      }
    });

    test("none there, or the signer repository failing, is a missing attestation", async () => {
      for (const [signer, why] of [["n/r", /nor a signed manifest with n\/r's release v9\.9\.9/], ["e/r", /e\/r's release v9\.9\.9 could not be read \(.*HTTP 500\)/]]) {
        const strict = await run(signer);
        assert.equal(strict.code, 1, strict.out);
        assert.match(strict.out, why);
        assert.match(strict.out, /\(--allow-unattested accepts that\)/);
        const lax = await run(signer, "--allow-unattested");
        assert.equal(lax.code, 0, lax.out);
        assert.match(lax.out, /release v9\.9\.9 of o\/r \(attestation not checked\)/);
      }
    });
  });
});

/**
 * The same source built for a site host (`DROPPEN_WEB_ROLE=site`): the build's
 * files, the public pages each drawn into a file of its own with a marker, and
 * what only a static host reads.
 */
function makeSite(name, edit = () => {}) {
  const dir = join(root, name);
  cpSync(dist, dir, { recursive: true });
  const page = (title) => SHELL.replace("<head>", '<head><meta name="droppen-hub" content="wss://hub.example" />').replace("Droppen", title).replace("<body>", `<body><h1>${title}</h1>`);
  const write = (path, body) => writeFileSync(join(dir, path), body);
  write("index.html", page("Front"));
  write("download.html", page("Download"));
  write("404.html", "<!doctype html><html><head><title>Not found</title></head><body><h1>Page not found</h1></body></html>");
  write("assets/site-1.js", "takeOver()");
  write("sitemap.xml", "<urlset/>");
  write("sw.js", RETIRING_WORKER);
  write("_headers", "/*\n");
  write("_redirects", "/link https://app.example/link 302\n");
  mkdirSync(join(dir, ".well-known"));
  write(HOSTS_PATH.slice(1), "{}");
  edit(dir, write);
  return dir;
}

/**
 * A static host serving that build as Cloudflare's assets do: a page's file
 * name redirects to its address, the app's routes to `app`, and an address
 * that is none is a 404. `answer(path)`: another answer there
 * (`{status, body, location, csp}`, each in place of its own).
 */
function fakeSite(dir, app, answer = () => ({})) {
  const names = new Map(filesOf(dir).map((f) => [`/${f.path}`, join(dir, f.path)]));
  const server = createServer((req, res) => {
    const path = new URL(req.url, "http://x").pathname;
    const file = path === "/" ? "/index.html" : names.has(`${path}.html`) ? `${path}.html` : path;
    const found = names.has(file) && !["/_headers", "/_redirects"].includes(file);
    const named = path.endsWith(".html") && found ? path.slice(0, -5).replace(/^\/index$/, "/") : null;
    const sent = ["/link", "/signin", "/sessions", "/move"].includes(path) ? `${app}${path}` : null;
    const own = {
      status: named ? 307 : sent ? 302 : found ? 200 : 404,
      location: named ?? sent,
      body: named || sent ? "" : readFileSync(found ? names.get(file) : names.get("/404.html")),
      csp: `default-src 'self'; script-src 'self' ${INLINE_HASH}; frame-ancestors 'none'; object-src 'none'`,
      ...answer(path, req),
    };
    if (own.refresh) res.setHeader("refresh", own.refresh);
    if (own.location) res.setHeader("location", own.location);
    if (own.csp) res.setHeader("content-security-policy", own.csp);
    res.statusCode = own.status;
    res.end(own.body);
  });
  return listen(server);
}

describe("verify-web.mjs against a site host", () => {
  const servers = [];
  const dir = makeSite("site");
  const siteManifest = { ...manifest, site: siteOf(dir, files) };
  const siteManifestFile = join(root, "site.json");
  writeFileSync(siteManifestFile, JSON.stringify(siteManifest));
  let app;
  before(async () => {
    const s = await fakeHub({ marker: "wss://hub.example" });
    servers.push(s.server);
    app = s.url;
  });
  after(() => {
    for (const s of servers) s.close();
  });
  /** The site host with `answer`, and the app's, checked in one run. */
  const check = async (answer, { manifest: file = siteManifestFile, only = false } = {}) => {
    const s = await fakeSite(dir, app, answer);
    servers.push(s.server);
    return verify(["--site", s.url, ...(only ? [] : ["--site", app]), "--manifest", file, "--hub-origin", "wss://hub.example"]);
  };

  test("every page at its address, its file's name, a 404 and the app's routes pass", async () => {
    const r = await check();
    assert.equal(r.code, 0, r.out);
    assert.match(r.out, /role: +a site host: every public page is a file of its own/);
    // The build's 5 files (its shell is the site's front page), the site's 5 more; 4 pages; a 404; the worker again; 4 routes sent on.
    assert.match(r.out, /files: +16 of 20 match, 4 redirect to http:\/\/127\.0\.0\.1:\d+, checked there \(10 files, 4 pages at their addresses, the 404 page/);
    assert.match(r.out, /worker: +\/sw\.js is the retiring worker/);
    assert.match(r.out, /policy: +5 of 5 pages/);
    assert.match(r.out, /4 pages' file names redirect to the pages' addresses on this site, checked there/);
  });

  test("a custom site host injecting a third-party script only when Accept names text/html keeps its site role and names the script on /, /download, and 404", async () => {
    const BEACON = "https://static.cloudflareinsights.com/beacon.min.js/vcd15cbe";
    const TAG = `<script defer src="${BEACON}"></script>`;
    const r = await check((path, req) => {
      if (!String(req.headers.accept ?? "").includes("text/html")) return {};
      if (path === "/") return { body: readFileSync(join(dir, "index.html"), "utf8").replace("</body>", `${TAG}</body>`) };
      if (path === "/download") return { body: readFileSync(join(dir, "download.html"), "utf8").replace("</body>", `${TAG}</body>`) };
      if (path.startsWith("/no-such-page-")) return { body: readFileSync(join(dir, "404.html"), "utf8").replace("</body>", `${TAG}</body>`) };
      return {};
    });
    assert.equal(r.code, 1, r.out);
    assert.match(r.out, /role: +a site host: every public page is a file of its own/);
    for (const re of [
      new RegExp(`- /: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[^\\n]*unexpected external <script>: ${escapeRegExp(BEACON)}`),
      new RegExp(`- /download: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[^\\n]*unexpected external <script>: ${escapeRegExp(BEACON)}`),
      new RegExp(`- /no-such-page-[0-9a-f]{16}: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[^\\n]*unexpected external <script>: ${escapeRegExp(BEACON)}`),
    ]) {
      assert.match(r.out, re);
    }
    assert.doesNotMatch(r.out, /\/p2p-probe\.html:.*not the same path/);
  });

  const changed = Buffer.from(SHELL.replace("<body>", "<body><h1>Download</h1><p>and more</p>"));
  for (const [what, answer, why] of [
    ["a page that is not as built", (path) => (path === "/download" ? { body: changed } : {}), /- \/download: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[\s\S]*- \/download\.html: redirects to \/download on this site, which does not serve the attested page/],
    ["a script of the pages that is not as built", (path) => (path === "/assets/site-1.js" ? { body: "evil()" } : {}), /- \/assets\/site-1\.js: sha256/],
    ["a page's file name sent to another page", (path) => (path === "/download.html" ? { location: "/" } : {}), /- \/download\.html: .*HTTP 307 → \/ /],
    ["the shell, or anything, for an address that is none", (path) => (path.startsWith("/no-such-page-") ? { status: 200 } : {}), /- \/no-such-page-[0-9a-f]{16}: HTTP 200 for an address that is none \(it must be a 404\)/],
    ["another page of a 404", (path) => (path.startsWith("/no-such-page-") ? { body: "sign in here" } : {}), /- \/no-such-page-[0-9a-f]{16}: sha256/],
    ["a route of the app served here", (path) => (path === "/signin" ? { status: 200, location: null, body: SHELL } : {}), /- \/signin: served here \(a site host sends the app's routes on to the app's\)/],
    ["a route of the app sent elsewhere", (path) => (path === "/signin" ? { location: "https://evil.example/signin" } : {}), /- \/signin: .*HTTP 302 → https:\/\/evil\.example\/signin \(not the same path on another site this run checks\)/],
    ["a page with no policy", (path) => (path === "/download" ? { csp: null } : {}), /- \/download: Content-Security-Policy: no Content-Security-Policy header/],
    ["a 404 with no policy", (path) => (path.startsWith("/no-such-page-") ? { csp: null } : {}), /- \/no-such-page-[0-9a-f]{16}: Content-Security-Policy: no Content-Security-Policy header/],
    ["a page pointed at another hub", (path) => (path === "/download" ? { body: readFileSync(join(dir, "download.html"), "utf8").replace("wss://hub.example", "wss://evil.example") } : {}), /- \/download: the page is pointed at the hub wss:\/\/evil\.example/],
    ["the app's own worker", (path) => (path === "/sw.js" ? { body: readFileSync(join(dist, "sw.js")) } : {}), /- \/sw\.js: sha256/],
    ["a front page that is not as built", (path) => (path === "/" ? { body: changed } : {}), /FAIL: http/],
  ]) {
    test(`${what} fails`, async () => {
      const r = await check(answer);
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, why);
    });
  }

  // A host that would be believed: every kind of address it is asked for, with every way to answer there. Only what the table names may pass.
  const KINDS = {
    "the front page": "/",
    "a page": "/download",
    "the 404 page": "/404",
    "the front page's file": "/index.html",
    "a page's file": "/download.html",
    "the 404 page's file": "/404.html",
    "a script of the pages": "/assets/site-1.js",
    "a file of every build": "/p2p-probe.js",
    "the worker": "/sw.js",
    "an address that is none": "/no-such-page-",
    "a route of the app": "/signin",
  };
  const FILES = Object.keys(KINDS).filter((kind) => kind.endsWith("'s file"));
  const NONE = "an address that is none";
  const ROUTE = "a route of the app";
  const asBuilt = (path) => readFileSync(path === "/signin" ? join(dist, "index.html") : join(dir, path === "/" ? "index.html" : path.startsWith("/no-such-page-") ? "404.html" : existsSync(join(dir, `${path}.html`)) ? `${path}.html` : path));
  const pageOf = (path) => (path === "/index.html" ? "/" : path.replace(/\.html$/, ""));
  const evil = "<!doctype html><script src=/evil.js></script>";
  const to = (status, location, body = evil) => ({ status, location, body, csp: null });
  const ANSWERS = [
    ["200, as built", (path) => ({ status: 200, location: null, body: asBuilt(path) }), Object.keys(KINDS).filter((kind) => kind !== NONE && kind !== ROUTE)],
    ["200, something else", () => to(200, null), []],
    ["200, as built, with a Refresh to another address", (path) => ({ status: 200, location: null, body: asBuilt(path), refresh: "0; url=https://evil.example/" }), []],
    ["203, something else", () => to(203, null), []],
    ["404, as built", (path) => ({ status: 404, location: null, body: asBuilt(path) }), [NONE]],
    ["404, something else", () => to(404, null), []],
    ["404, as built, with a Refresh to another address", (path) => ({ status: 404, location: null, body: asBuilt(path), refresh: "0; url=https://evil.example/" }), []],
    ["500, as built", (path) => ({ status: 500, location: null, body: asBuilt(path) }), []],
    ...[301, 302, 303, 307, 308].flatMap((status) => [
      [`${status} to the same path on the app's host`, (path) => to(status, `${app}${path}`), [ROUTE]],
      [`${status} to the page of that file, here`, (path) => to(status, pageOf(path)), FILES],
    ]),
    // Statuses a browser does not follow: it shows the body.
    ...[300, 304, 305].flatMap((status) => [
      [`${status} to the same path on the app's host`, (path) => to(status, `${app}${path}`), []],
      [`${status} to the page of that file, here`, (path) => to(status, pageOf(path)), []],
    ]),
    ["302 to itself", (path) => to(302, path), []],
    ["302 to the front page", () => to(302, "/"), ["the front page's file"]],
    ["302 to another page", () => to(302, "/404"), ["the 404 page's file"]],
    ["302 to the page of that file with a query", (path) => to(302, `${pageOf(path)}?x`), []],
    ["302 to the same path on the app's host with a query", (path) => to(302, `${app}${path}?x`), []],
    ["302 to another path on the app's host", () => to(302, `${app}/link`), []],
    ["302 to the same path on a host this run does not check", (path) => to(302, `https://evil.example${path}`), []],
    ["302 to nowhere", () => to(302, null), []],
  ];
  for (const [what, answer, passing] of ANSWERS) {
    test(`answered ${what}: ${passing.length ? `only ${passing.join(", ")} may be` : "nothing may be"}`, async () => {
      const passed = await Promise.all(
        Object.entries(KINDS).map(async ([kind, asked]) => {
          const hit = (path) => (asked.endsWith("-") ? path.startsWith(asked) : path === asked);
          const r = await check((path) => (hit(path) ? answer(path) : {}));
          assert.ok(r.code === 0 || r.code === 1, `${kind}: ${r.out}`);
          return r.code === 0 ? kind : null;
        }),
      );
      assert.deepEqual(passed.filter(Boolean), Object.keys(KINDS).filter((kind) => passing.includes(kind)));
    });
  }

  for (const [what, app] of [
    ["is not there", () => to(404, null)],
    ["is sent back", (path, site) => to(302, `${site}${path}`)],
    ["is sent to itself", (path) => to(302, path)],
    ["is sent anywhere else", () => to(302, "https://evil.example/")],
  ]) {
    test(`a route of the app fails when, on the app's host, it ${what}`, async () => {
      const urls = {};
      const host = await fakeHub({ marker: "wss://hub.example", redirect: (path) => (path === "/signin" ? app(path, urls.site).location : null), redirectStatus: 302, missing: (path) => path === "/signin" && app(path, urls.site).status === 404 });
      const site = await fakeSite(dir, host.url);
      servers.push(host.server, site.server);
      urls.site = site.url;
      for (const order of [[site.url, host.url], [host.url, site.url]]) {
        const r = await verify([...order.flatMap((url) => ["--site", url]), "--manifest", siteManifestFile, "--hub-origin", "wss://hub.example"]);
        assert.equal(r.code, 1, r.out);
        assert.match(r.out, /- \/signin: sent on to http:\/\/127\.0\.0\.1:\d+, which does not answer it itself: .*HTTP (404|302)/);
      }
    });
  }

  describe("droppen.app's own names", () => {
    /** The CLI with `hosts` (`{name: url}`) in the place of the names; nothing else is reached. */
    const names = join(root, "names.mjs");
    writeFileSync(names, `const real = globalThis.fetch;
const hosts = JSON.parse(process.env.TEST_HOSTS);
globalThis.fetch = (url, init) => {
  const u = new URL(url);
  if (!hosts[u.host]) throw new TypeError("no host " + u.host);
  return real(hosts[u.host] + u.pathname + u.search, init);
};
`);
    const run = (hosts) =>
      verify([...Object.keys(hosts).flatMap((name) => ["--site", `https://${name}`]), "--manifest", siteManifestFile, "--hub-origin", "wss://hub.example"], { TEST_HOSTS: JSON.stringify(hosts), NODE_OPTIONS: `--import=${pathToFileURL(names)}` });
    const start = async (made) => {
      const s = await made;
      servers.push(s.server);
      return s.url;
    };
    const MY = "https://my.droppen.app";
    const WWW = "https://www.droppen.app";

    test("the app's host and the site's pass", async () => {
      const r = await run({ "my.droppen.app": app, "www.droppen.app": await start(fakeSite(dir, MY)) });
      assert.equal(r.code, 0, r.out);
    });

    test("the app's host is held to the app, whatever it serves", async () => {
      // Two site hosts that send the app's routes to each other: the app is nowhere.
      const r = await run({ "my.droppen.app": await start(fakeSite(dir, WWW)), "www.droppen.app": await start(fakeSite(dir, MY)) });
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, /FAIL: https:\/\/my\.droppen\.app does not serve the attested build:[\s\S]*- \/: sha256/);
      assert.equal(r.out.match(/role: +a site host/g)?.length, 1, "www alone");
    });

    test("the site's host is held to the site's pages, the app's shell at / or not", async () => {
      const r = await run({ "my.droppen.app": app, "www.droppen.app": app });
      assert.equal(r.code, 1, r.out);
      assert.match(r.out, /FAIL: https:\/\/www\.droppen\.app does not serve the attested build:[\s\S]*- \/download: sha256/);
    });

    test("a site host injecting a third-party script only when Accept names text/html fails on public pages and 404, and checks redirect targets with text/html", async () => {
      const BEACON = "https://static.cloudflareinsights.com/beacon.min.js/vcd15cbe";
      const TAG = `<script defer src="${BEACON}"></script>`;
      const siteAccept = new Map();
      const appAccept = new Map();
      const appWithProbe = await start(
        fakeHub({
          marker: "wss://hub.example",
          onRequest: (path, req) => appAccept.set(path, String(req.headers.accept ?? "")),
        }),
      );
      const injectedSite = await start(
        fakeSite(dir, MY, (path, req) => {
          siteAccept.set(path, String(req.headers.accept ?? ""));
          if (!String(req.headers.accept ?? "").includes("text/html")) return {};
          if (path === "/") return { body: readFileSync(join(dir, "index.html"), "utf8").replace("</body>", `${TAG}</body>`) };
          if (path === "/download") return { body: readFileSync(join(dir, "download.html"), "utf8").replace("</body>", `${TAG}</body>`) };
          if (path.startsWith("/no-such-page-")) return { body: readFileSync(join(dir, "404.html"), "utf8").replace("</body>", `${TAG}</body>`) };
          return {};
        }),
      );
      const r = await run({ "my.droppen.app": appWithProbe, "www.droppen.app": injectedSite });
      assert.equal(r.code, 1, r.out);
      for (const re of [
        new RegExp(`- /: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[^\\n]*unexpected external <script>: ${escapeRegExp(BEACON)}`),
        new RegExp(`- /download: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[^\\n]*unexpected external <script>: ${escapeRegExp(BEACON)}`),
        new RegExp(`- /no-such-page-[0-9a-f]{16}: sha256 [0-9a-f]{64}, attested [0-9a-f]{64}[^\\n]*unexpected external <script>: ${escapeRegExp(BEACON)}`),
      ]) {
        assert.match(r.out, re);
      }
      for (const p of ["/", "/download", "/index.html", "/download.html", "/404", "/404.html", "/link", "/signin", "/sessions", "/move"]) {
        assert.match(siteAccept.get(p) ?? "", /text\/html/, `site ${p} must be requested with browser Accept`);
      }
      for (const p of ["/assets/site-1.js", "/assets/app-1.js", "/p2p-probe.js", "/sw.js", "/sitemap.xml"]) {
        assert.doesNotMatch(siteAccept.get(p) ?? "", /text\/html/, `site ${p} must not be requested as text/html`);
      }
      for (const p of ["/link", "/signin", "/sessions", "/move"]) {
        assert.match(appAccept.get(p) ?? "", /text\/html/, `redirect target ${p} must be requested with browser Accept`);
      }

      // Redirect target failing only when Accept names text/html must fail the site host's redirect check too.
      const pickyApp = await start(
        fakeHub({
          marker: "wss://hub.example",
          missing: (path, req) => path === "/signin" && String(req.headers.accept ?? "").includes("text/html"),
        }),
      );
      const badRedirect = await run({ "www.droppen.app": await start(fakeSite(dir, MY)), "my.droppen.app": pickyApp });
      assert.equal(badRedirect.code, 1, badRedirect.out);
      assert.match(badRedirect.out, /- \/signin: sent on to https:\/\/my\.droppen\.app, which does not answer it itself: .*HTTP 404/);
    });
  });

  test("the app's routes need the app's host in the same run", async () => {
    const r = await check(undefined, { only: true });
    assert.equal(r.code, 1, r.out);
    assert.match(r.out, /- \/link: .*\(not the same path on another site this run checks\)/);
  });

  test("a manifest that lists no site host's files passes no such host", async () => {
    const r = await check(undefined, { manifest: manifestFile });
    assert.equal(r.code, 1, r.out);
  });

  test("the site's list is held to its own digest, and must name the pages checked by it", async () => {
    const m = siteManifest;
    for (const [name, list, why] of [
      ["digest", { ...m.site, digest: m.digest }, /its digest does not match its own file list \(the site host's\)/],
      ["none", null, /no files \(the site host's\)/],
      ["no-404", (() => { const files404 = m.site.files.filter((f) => f.path !== "404.html"); return { files: files404, digest: digestOf(files404) }; })(), /no 404\.html \(the site host's\)/],
    ]) {
      const file = join(root, `site-bad-${name}.json`);
      writeFileSync(file, JSON.stringify({ ...m, site: list }));
      const r = await check(undefined, { manifest: file });
      assert.equal(r.code, 2, r.out);
      assert.match(r.out, why);
    }
  });

  test("web-manifest.mjs --site lists the site's own files, compares them, and takes only a site host's build", async () => {
    const run = (args) =>
      new Promise((resolve) => execFile(process.execPath, [manifestScript, ...args], (error, stdout, stderr) => resolve({ code: error ? error.code : 0, out: stdout + stderr })));
    const out = join(root, "written.json");
    const wrote = await run([dist, "--site", dir, "--out", out]);
    assert.equal(wrote.code, 0, wrote.out);
    const m = JSON.parse(readFileSync(out, "utf8"));
    assert.equal(m.digest, manifest.digest, "the build is named by the same digest");
    assert.deepEqual(m.site.files.map((f) => f.path), [HOSTS_PATH.slice(1), "404.html", "assets/site-1.js", "download.html", "index.html", "sitemap.xml"]);
    assert.equal(m.site.files.find((f) => f.path === "download.html").sha256, sha(unmark(readFileSync(join(dir, "download.html"))).body), "a page is listed without its marker");
    assert.equal((await run([dist, "--site", dir, "--check", out])).code, 0);
    assert.match((await run([dist, "--check", out])).out, /OK[\s\S]*also lists 6 files of the site host's build, not compared here/);

    const other = makeSite("site-other", (_, write) => write("download.html", "another"));
    const differs = await run([dist, "--site", other, "--check", out]);
    assert.equal(differs.code, 1, differs.out);
    assert.match(differs.out, /site host: differs +download\.html/);
    const older = await run([dist, "--site", dir, "--check", manifestFile]);
    assert.equal(older.code, 1, older.out);
    assert.match(older.out, /lists no site host's files/);

    const noFile = makeSite("site-short", (at) => rmSync(join(at, "p2p-probe.js")));
    assert.match((await run([dist, "--site", noFile])).out, /missing: p2p-probe\.js/);
    assert.match((await run([dist, "--site", dist])).out, /sw\.js is not the retiring worker/);
  });
});
