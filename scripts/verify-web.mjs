#!/usr/bin/env node
// Check that a site serves the attested open-source web build, byte for byte
// (docs/web-integrity.md). Node >= 20, no dependencies, no credentials.
//
//   node scripts/verify-web.mjs                        droppen.app's three hosts —
//                                                      my.droppen.app (the app),
//                                                      www.droppen.app (the site) and
//                                                      droppen.app — each against the
//                                                      latest release's manifest
//   node scripts/verify-web.mjs --site URL             another hub (or a local one);
//                                                      repeat it for each of its hosts
//   node scripts/verify-web.mjs --release v0.2.109     against that release's manifest
//   node scripts/verify-web.mjs --manifest FILE|URL    against a manifest you built
//                                                      yourself (scripts/web-manifest.mjs)
//
// Options:
//   --repo OWNER/NAME        where releases come from (default getdroppen/droppen)
//   --signer-repo OWNER/NAME whose .github/workflows/release.yml built and attested
//                            the manifest (default getdroppen/droppen, the source)
//   --bundle FILE            the Sigstore bundle for --manifest FILE
//   --hub-origin ORIGIN      another hub origin the page may be pointed at
//                            (default: the site's own, wss://<its host>, and
//                            wss://api.droppen.app for droppen.app's hosts)
//   --require-attestation    fail unless `gh attestation verify` checked the manifest
//                            (the default for a release manifest, or with --bundle)
//   --allow-unattested       accept a release manifest whose attestation was not
//                            checked (no gh, or no bundle published)
//   --allow-older            accept a site that serves an earlier release's build
//                            (one of the last --releases), checked against that
//                            release, instead of failing it
//   --releases N             how many recent releases to search for the build a
//                            site serves when it is not the latest's (default 30)
//
// What it does:
//   1. asks the site which build it serves (`/.well-known/droppen-build`);
//   2. takes the latest release's manifest (GitHub's latest release of
//      --repo, as install.sh takes it; or the one named), which must have
//      that digest: a site serving an earlier release's build fails, naming
//      that release, unless --allow-older. A site that does not say which
//      build it serves (no answer there, or not a build digest) is compared
//      with the latest release's manifest all the same. It checks the manifest's
//      attestation with `gh attestation verify --bundle` — that
//      needs `gh` installed but no GitHub login. A release without a bundle
//      of its own (getdroppen/releases, up to v0.2.126: its manifest was
//      staged by the release script, the same files but not the bytes CI
//      signed) is checked through the signer repository's release of the same
//      tag: its manifest, which must have the same digest, and that
//      manifest's bundle;
//   3. fetches every file the manifest lists, and the shell at the routes any
//      host serves it on (the app's `/`, `/link`, `/signin`, `/sessions`,
//      `/move`; the site's `/security`, `/download`), and compares sha256s.
//      Pages (the shell, HTML files, public pages, the 404 page, and app
//      routes) are fetched with a browser navigation `Accept` header
//      (`text/html,application/xhtml+xml,…`) so host-side HTML injection
//      triggered by `Accept: text/html` is seen; when a page differs and
//      contains an external `<script src="…">`, the failure names the page
//      and the script URL.
//      Nothing is followed: an answer that redirects passes only when it
//      sends the browser to the same path on another site this run checks,
//      where that is checked in turn (droppen.app's `/` goes to www, www's
//      `/link` to my), or, for `/index.html` alone, to `/` on the same site
//      (a static host's way with the file's own name), which passes only if
//      `/` serves the attested shell there. Only the statuses a browser
//      follows (301, 302, 303, 307, 308) count as redirects, and the whole
//      URL it is sent to must be that path. The shell is compared after
//      removing the one thing the hub adds,
//      `<meta name="droppen-hub" content="<origin>" />`
//      (or its `rh-hub` predecessor for one release) right
//      after `<head>`, whose origin — where the page signs in and sends all
//      hub traffic — must be that host's own or the site's canonical API
//      origin (`wss://api.droppen.app` for droppen.app's hosts; this is what
//      a cloud build writes), or a --hub-origin. Every page,
//      on every host, must come with a Content-Security-Policy header that lets
//      scripts (elements and attributes) run only from the host itself and the
//      pages' own inline scripts, lets no other site frame the page
//      (`frame-ancestors` 'none' or 'self') and loads no plugin content
//      (`object-src`, or `default-src`, 'none' or 'self'). A page without one
//      fails.
//      A site host built ahead of time (www.droppen.app; docs/web-deploy.md) has
//      no shell: each public page is a file of its own, which the manifest
//      lists under `site`. There this fetches the build's files with the
//      site's own in their place; every page at its address (`/download`; its
//      file's name, `/download.html`, may redirect there and nowhere else); an
//      address made up for this run, which must be a 404 with the attested
//      `404.html`; and the app's routes, which must redirect to the same path
//      on another site this run checks. Every page is compared and held to its
//      policy as the shell is. A host is taken for one by what `/` serves, and
//      www.droppen.app always, unless `/` there is the attested shell;
//   4. reads the integrity table in the attested `sw.js` — the sha256 of every
//      asset and of the shell, which the service worker checks the browser's
//      cache against, and the shell's inline scripts its offline shell is
//      served with — and fails unless it is the manifest's files exactly, or
//      when the worker has no table at all. `/sw.js`, fetched as the browser
//      does and as a browser's update check does (`Service-Worker: script`),
//      must be that worker, or the retiring worker a host that holds no app
//      serves instead (it empties the caches and unregisters itself), byte
//      for byte.
//
// Each site is checked on its own, one after the other.
// Exit status: 0 pass, 1 fail (any site), 2 could not check (and none failed).
//
// For tests only: DROPPEN_VERIFY_GITHUB_API and DROPPEN_VERIFY_GITHUB replace
// https://api.github.com and https://github.com.
//
// It proves what the site served to this script just now. It cannot prove what
// the site serves anyone else, or later; see docs/web-integrity.md.

import { execFileSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const FORMAT = "droppen-web-manifest/1";
const BUILD_INFO = "/.well-known/droppen-build";
const BUNDLE_ASSET = "web-manifest.sigstore.json";
/** The site host of {@link DEFAULT_SITES}: the public pages, each a file of its own. */
const SITE_HOST = "https://www.droppen.app";
/** The app's: never a site host, whatever it serves. */
const APP_HOST = "https://my.droppen.app";
/** The sites checked when none is named: droppen.app's app, site and apex hosts. */
const DEFAULT_SITES = ["https://my.droppen.app", "https://www.droppen.app", "https://droppen.app"];
/**
 * Client-side routes a hub answers with the shell on one host or another —
 * the app's and the site's; on each site each must be the shell, or a
 * redirect to the same path on another site this run checks.
 */
const SHELL_ROUTES = ["/", "/link", "/signin", "/sessions", "/move", "/security", "/download"];
/** Of {@link SHELL_ROUTES}, the app's, which a site host sends on to the app's host. */
const APP_ROUTES = ["/link", "/signin", "/sessions", "/move"];
/**
 * The files of a site host's build that say how it is served, and that no
 * address serves: what they do is checked (the pages' policies, the redirects).
 */
export const SITE_HOST_FILES = ["_headers", "_redirects"];
/**
 * What a host that holds no app (droppen.app once the app moved, www) serves
 * at `/sw.js`, and every host for a worker fetched from anywhere else: a
 * worker that empties the origin's caches and unregisters itself, touching
 * nothing else (docs/web-integrity.md). Accepted at `/sw.js` byte for byte only.
 */
export const RETIRING_WORKER =
  'self.addEventListener("install",()=>self.skipWaiting());self.addEventListener("activate",e=>e.waitUntil((async()=>{for(const k of await caches.keys())await caches.delete(k);await self.registration.unregister();})()));\n';
// Nothing about whoever runs this goes out: no cookies, no tokens, this header.
const HEADERS = { "user-agent": "droppen-verify-web/1" };
/**
 * What a browser sends in `Accept` when opening a web page (the Fetch
 * standard's navigation value). Hosting features such as analytics injection
 * can alter HTML only when `Accept` names `text/html`.
 */
export const PAGE_ACCEPT = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
const GITHUB_API = process.env.DROPPEN_VERIFY_GITHUB_API || "https://api.github.com";
const GITHUB = process.env.DROPPEN_VERIFY_GITHUB || "https://github.com";

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const bytewise = (a, b) => Buffer.compare(Buffer.from(a.path), Buffer.from(b.path));
const digestOf = (files) => `sha256:${sha256([...files].sort(bytewise).map((f) => `${f.sha256}  ${f.path}\n`).join(""))}`;

class Unchecked extends Error {}

function parseArgs(argv) {
  const opts = {
    sites: [],
    // The release files live in the public binaries repository; the workflow
    // that builds and attests them runs in the source repository.
    repo: "getdroppen/droppen",
    signerRepo: "getdroppen/droppen",
    releases: 30,
    requireAttestation: false,
    allowUnattested: false,
    allowOlder: false,
    hubOrigins: [],
  };
  const valued = {
    "--repo": "repo",
    "--signer-repo": "signerRepo",
    "--release": "release",
    "--manifest": "manifest",
    "--bundle": "bundle",
    "--releases": "releases",
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a in valued) {
      if (argv[i + 1] === undefined) throw new Unchecked(`${a} needs a value`);
      opts[valued[a]] = argv[++i];
    } else if (a === "--site") {
      if (argv[i + 1] === undefined) throw new Unchecked(`${a} needs a value`);
      opts.sites.push(argv[++i]);
    } else if (a === "--hub-origin") {
      if (argv[i + 1] === undefined) throw new Unchecked(`${a} needs a value`);
      opts.hubOrigins.push(argv[++i].toLowerCase());
    } else if (a === "--require-attestation") opts.requireAttestation = true;
    else if (a === "--allow-unattested") opts.allowUnattested = true;
    else if (a === "--allow-older") opts.allowOlder = true;
    else if (a === "-h" || a === "--help") opts.help = true;
    else throw new Unchecked(`unknown argument ${a} (see --help)`);
  }
  if (!opts.sites.length) opts.sites = [...DEFAULT_SITES];
  opts.sites = [
    ...new Set(
      opts.sites.map((site) => {
        const bare = site.replace(/\/+$/, "");
        if (!/^https?:\/\/[^/?#@]+$/.test(bare)) throw new Unchecked(`--site must be an origin like https://droppen.app, not ${site}`);
        return new URL(bare).origin;
      }),
    ),
  ];
  if (!/^[\w.-]+\/[\w.-]+$/.test(opts.repo)) throw new Unchecked(`--repo must be OWNER/NAME`);
  if (!/^[\w.-]+\/[\w.-]+$/.test(opts.signerRepo)) throw new Unchecked(`--signer-repo must be OWNER/NAME`);
  if (opts.release && opts.manifest) throw new Unchecked("give --release or --manifest, not both");
  if (opts.bundle && !opts.manifest) throw new Unchecked("--bundle goes with --manifest");
  if (opts.requireAttestation && opts.allowUnattested) throw new Unchecked("give --require-attestation or --allow-unattested, not both");
  if (opts.allowOlder && (opts.release || opts.manifest)) throw new Unchecked("--allow-older goes with the check against the latest release, not with --release or --manifest");
  for (const o of opts.hubOrigins) if (!/^wss?:\/\/[^/]+$/.test(o)) throw new Unchecked(`--hub-origin must be like wss://hub.example, not ${o}`);
  opts.releases = Number(opts.releases);
  if (!Number.isInteger(opts.releases) || opts.releases < 1 || opts.releases > 100) throw new Unchecked("--releases must be 1 to 100");
  return opts;
}

async function get(url, { json = false, optional = false, headers = {}, status = 200 } = {}) {
  let res;
  try {
    // Never follow a redirect: what is checked is what this origin serves.
    res = await fetch(url, { headers: { ...HEADERS, "cache-control": "no-cache", ...headers }, redirect: "manual" });
  } catch (error) {
    throw new Unchecked(`${url}: ${error.cause?.message ?? error.message}`);
  }
  if (optional && res.status === 404) return null;
  if (res.status !== status) {
    const where = res.headers.get("location");
    throw Object.assign(new Error(`${url}: HTTP ${res.status}${where ? ` → ${where}` : ""}`), { status: res.status, location: where });
  }
  // A browser leaves the page for the address this header names, whatever the page is.
  if (res.headers.has("refresh")) throw new Error(`${url}: a Refresh header (${res.headers.get("refresh")}) sends the browser on`);
  const body = Buffer.from(await res.arrayBuffer());
  if (!json) return { body, headers: res.headers };
  try {
    return JSON.parse(body.toString("utf8"));
  } catch {
    throw new Error(`${url}: not JSON`);
  }
}

/** GitHub release downloads redirect to a CDN; those are followed. */
async function download(url) {
  const res = await fetch(url, { headers: HEADERS, redirect: "follow" });
  if (res.status === 404) return null;
  if (!res.ok) throw new Unchecked(`${url}: HTTP ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
}

function checkManifest(manifest, where) {
  const fail = (why) => {
    throw new Unchecked(`${where}: ${why}`);
  };
  if (manifest?.format !== FORMAT) fail(`not a ${FORMAT} manifest`);
  const list = ({ digest, files }, needed, which = "") => {
    if (!Array.isArray(files) || !files.length) fail(`no files${which}`);
    for (const f of files) {
      if (typeof f.path !== "string" || !/^[A-Za-z0-9._~-]+(\/[A-Za-z0-9._~-]+)*$/.test(f.path) || f.path.split("/").some((s) => s === "." || s === ".."))
        fail(`bad path ${JSON.stringify(f.path)}${which}`);
      if (typeof f.sha256 !== "string" || !/^[0-9a-f]{64}$/.test(f.sha256)) fail(`bad sha256 for ${f.path}${which}`);
    }
    for (const name of needed) if (!files.some((f) => f.path === name)) fail(`no ${name}${which}`);
    if (digestOf(files) !== digest) fail(`its digest does not match its own file list${which}`);
  };
  list(manifest, ["index.html"]);
  if (manifest.site !== undefined) list(manifest.site ?? {}, ["index.html", "404.html"], " (the site host's)");
  return manifest;
}

/** A release's `web-manifest.json`: `{tag, bytes, manifest}`, or `null` when it has none. */
async function releaseFile(opts, tag) {
  const bytes = await download(`${GITHUB}/${opts.repo}/releases/download/${encodeURIComponent(tag)}/web-manifest.json`);
  return bytes && { tag, bytes, manifest: JSON.parse(bytes.toString("utf8")) };
}

/** GitHub's API, read anonymously; a failure is `Unchecked`. */
async function githubApi(path, why) {
  const api = `${GITHUB_API}${path}`;
  let res;
  try {
    res = await fetch(api, { headers: { ...HEADERS, accept: "application/vnd.github+json" } });
  } catch (error) {
    throw new Unchecked(`${api}: ${error.cause?.message ?? error.message}`);
  }
  if (!res.ok) throw new Unchecked(`${api}: HTTP ${res.status} (${why})`);
  return res.json();
}

/**
 * The latest release of `--repo` — GitHub's latest release, the one
 * install.sh installs — and its manifest: `{tag, bytes, manifest}`. Asked
 * once a run (`memo`), for every site.
 */
function latestRelease(opts, memo) {
  if (!memo.has("latest")) {
    memo.set(
      "latest",
      (async () => {
        const release = await githubApi(
          `/repos/${opts.repo}/releases/latest`,
          `is ${opts.repo} public, with a release? otherwise name one with --release or --manifest`,
        );
        const tag = release?.tag_name;
        if (typeof tag !== "string" || !tag) throw new Unchecked(`the latest release of ${opts.repo} has no tag`);
        const found = release.assets?.some((a) => a.name === "web-manifest.json") ? await releaseFile(opts, tag) : null;
        if (!found) throw new Unchecked(`the latest release of ${opts.repo}, ${tag}, has no web-manifest.json; name a release with --release`);
        return found;
      })(),
    );
  }
  return memo.get("latest");
}

/**
 * The release manifest to compare with: `{match, latest}`. `match`: the
 * named release's (`--release`), or else the latest release's when it has
 * the site's `digest` or the site names none, or else the newest of the last
 * --releases releases that has it (which is then not the latest's), or
 * `null`. `latest`: the latest release's tag (`null` with --release).
 */
async function releaseManifest(opts, digest, memo) {
  if (opts.release) {
    const found = await releaseFile(opts, opts.release);
    if (!found) throw new Unchecked(`release ${opts.release} of ${opts.repo} has no web-manifest.json`);
    return { match: found, latest: null };
  }
  const latest = await latestRelease(opts, memo);
  if (!digest || latest.manifest?.digest === digest) return { match: latest, latest: latest.tag };
  const releases = await githubApi(
    `/repos/${opts.repo}/releases?per_page=${opts.releases}`,
    `is ${opts.repo} public? otherwise name a manifest with --manifest`,
  );
  for (const release of releases) {
    if (release.draft || release.tag_name === latest.tag || !release.assets?.some((a) => a.name === "web-manifest.json")) continue;
    const found = await releaseFile(opts, release.tag_name);
    if (found?.manifest?.digest === digest) return { match: found, latest: latest.tag };
  }
  return { match: null, latest: latest.tag };
}

/**
 * The signed copy of a release's manifest, for a release that carries no
 * Sigstore bundle of its own. The files of getdroppen/releases (where releases
 * were published up to v0.2.126) were staged by scripts/release-public.sh on
 * the release Mac, whose manifest lists the same files as the one
 * release.yml builds and attests in the signer repository, but is not the
 * same bytes (CI's also names the repository and the build time); a bundle
 * signs bytes. So both are taken from the signer repository's release of the
 * same tag, the manifest and its bundle, and the manifest must have the
 * release's digest: the site is then compared with the signed manifest.
 *
 * `{manifestBytes, bundleBytes}`; `{failure}` when the signer repository
 * signs another build under that tag (or a manifest that is not one);
 * `{missing}` when it has no signed copy to give (none published, or its
 * release could not be read), which is a missing attestation, as when the
 * release has no bundle.
 */
async function signedCopy(opts, tag, digest) {
  const at = (asset) => `${GITHUB}/${opts.signerRepo}/releases/download/${encodeURIComponent(tag)}/${asset}`;
  let manifestBytes, bundleBytes;
  try {
    [manifestBytes, bundleBytes] = await Promise.all([download(at("web-manifest.json")), download(at(BUNDLE_ASSET))]);
  } catch (error) {
    return { missing: `no Sigstore bundle published with this release, and ${opts.signerRepo}'s release ${tag} could not be read (${error.message})` };
  }
  if (!manifestBytes || !bundleBytes)
    return { missing: `no Sigstore bundle published with this release, nor a signed manifest with ${opts.signerRepo}'s release ${tag}` };
  const where = `the signed manifest of ${opts.signerRepo}'s release ${tag}`;
  let signed;
  try {
    signed = checkManifest(JSON.parse(manifestBytes.toString("utf8")), where);
  } catch (error) {
    return { failure: error instanceof Unchecked ? error.message : `${where}: ${error.message}` };
  }
  if (signed.digest !== digest) return { failure: `${where} is ${signed.digest}, not the release's ${digest}` };
  return { manifestBytes, bundleBytes };
}

/** `gh attestation verify` against the bundle; `{ok, note}`. */
function attest(opts, manifestBytes, bundleBytes, tag) {
  if (!bundleBytes)
    return { ok: false, note: opts.manifest ? "not checked: add --bundle to check this manifest's attestation" : "not checked: no Sigstore bundle published with this release" };
  try {
    execFileSync("gh", ["--version"], { stdio: "ignore" });
  } catch {
    return { ok: false, note: "not checked: install the GitHub CLI (gh) to verify the attestation" };
  }
  const dir = mkdtempSync(join(tmpdir(), "droppen-verify-"));
  try {
    writeFileSync(join(dir, "web-manifest.json"), manifestBytes);
    writeFileSync(join(dir, BUNDLE_ASSET), bundleBytes);
    // The attestation names the repository whose workflow signed it, which is
    // the source repository, not the one the files were downloaded from.
    const args = ["attestation", "verify", join(dir, "web-manifest.json"), "--bundle", join(dir, BUNDLE_ASSET), "--repo", opts.signerRepo,
      "--signer-workflow", `${opts.signerRepo}/.github/workflows/release.yml`];
    if (tag) args.push("--source-ref", `refs/tags/${tag}`);
    execFileSync("gh", args, { stdio: ["ignore", "pipe", "pipe"] });
    return { ok: true, note: `verified: built by ${opts.signerRepo}/.github/workflows/release.yml${tag ? ` at ${tag}` : ""} (gh attestation verify)` };
  } catch (error) {
    const said = `${error.stderr ?? ""}${error.stdout ?? ""}`.trim().split("\n").slice(-3).join(" / ");
    return { ok: false, failed: true, note: `FAILED: ${said || error.message}` };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * The shell as built: the served bytes without the hub's marker. Only the
 * exact tag the hub writes, in the one place it writes it, with an origin for
 * a value — anything else stays and fails the comparison.
 */
export function unmark(html) {
  const text = html.toString("latin1");
  const m = /^([\s\S]*?<head>)<meta name="(droppen-hub|rh-hub)" content="(wss?:\/\/[A-Za-z0-9.:[\]-]+)" \/>/.exec(text);
  if (!m || m[1].indexOf("<head>") !== m[1].length - "<head>".length) return { body: html, origin: null, marker: null };
  return { body: Buffer.concat([html.subarray(0, m[1].length), html.subarray(m[0].length)]), origin: m[3], marker: m[2] };
}

/**
 * The site a redirect from `path` on `site` sends the browser to, when it is
 * the same path (and query) on another of `sites` — which this run checks, so
 * what the browser gets there is checked too; `null` for anywhere else.
 */
export function checkedRedirect(location, site, path, sites) {
  if (!location) return null;
  let to;
  try {
    to = new URL(location, `${site}${path}`);
  } catch {
    return null;
  }
  if (to.origin === new URL(site).origin || !sites.includes(to.origin)) return null;
  // The whole URL, so an empty `?`, a fragment or a user name in it is not the same path.
  return to.href === new URL(path, to.origin).href ? to.origin : null;
}

/**
 * Whether a redirect from `path` on `site` is the one a static host gives the
 * shell's file name: `/index.html` to `/` on the same site, with no query or
 * fragment. Cloudflare's assets do that by default. `/` is a shell route, so
 * what the browser gets there is checked on this very site, and the file
 * counts as served only when that check passes; any other redirect of it
 * still fails.
 */
export function indexToRoot(location, site, path) {
  if (path !== "/index.html" || !location) return false;
  let to;
  try {
    to = new URL(location, `${site}${path}`);
  } catch {
    return false;
  }
  // The whole URL: an empty `?` or a user name would have the browser ask for another one.
  return to.href === `${new URL(site).origin}/`;
}

/**
 * The page a static host redirects a page's file name to: `/download` for
 * `/download.html`, `/` for `/index.html`, on the same site, with no query or
 * fragment; `null` for any other redirect. As with {@link indexToRoot}, the
 * file counts as served only when the page there is the attested one.
 */
export function fileToPage(location, site, path) {
  if (!path.endsWith(".html") || !location) return null;
  const page = pageAddress(path);
  let to;
  try {
    to = new URL(location, `${site}${path}`);
  } catch {
    return null;
  }
  return to.href === `${new URL(site).origin}${page}` ? page : null;
}

/** Where a static host serves a page's file (`/download.html`): `/download`, and `/index.html` at `/`. */
const pageAddress = (path) => (path === "/index.html" ? "/" : path.slice(0, -".html".length));

/**
 * What to ask a site host for, by the manifest: the build's files with the
 * site's own in their place, the worker a host without the app serves, every
 * page at its address, the page of an address that is none, and the app's
 * routes.
 */
function siteChecks(manifest) {
  const own = new Map(manifest.site.files.map((f) => [f.path, f]));
  const files = [...manifest.files.filter((f) => !own.has(f.path)), ...own.values()].map((f) => (f.path === "sw.js" ? { ...f, sha256: sha256(RETIRING_WORKER) } : f));
  const ask = (url, want, more = {}) => ({ url, want, isShell: own.has(want.path) && want.path.endsWith(".html"), ...more });
  return [
    ...files.map((f) => ask(`/${f.path}`, f)),
    ...files.filter((f) => f.path === "sw.js").map((f) => ask("/sw.js", f, { asWorker: true })),
    ...files.filter((f) => f.path.endsWith(".html")).map((f) => ask(pageAddress(`/${f.path}`), f, { page: true })),
    ask(`/no-such-page-${randomBytes(8).toString("hex")}`, own.get("404.html"), { missing: true }),
    ...APP_ROUTES.map((url) => ({ url, elsewhere: true })),
  ];
}

/**
 * The statuses a browser follows (the Fetch standard's redirect statuses). Any
 * other 3xx — 300, 304, 305, 306 — it does not: it shows that answer's own
 * body, which is then what the person gets at that URL, unchecked.
 */
const FOLLOWED = new Set([301, 302, 303, 307, 308]);
const followed = (error) => FOLLOWED.has(error.status);

/** The hub origin a site's own pages name: `wss://` for https, `ws://` for http. */
export function siteHubOrigin(site) {
  const url = new URL(site);
  return `${url.protocol === "https:" ? "wss" : "ws"}://${url.host}`.toLowerCase();
}

/**
 * droppen.app's canonical machine (API) origin, which every page there dials,
 * and whose marker every build's service worker accepts for its offline shell
 * (web/public/sw.js `CANONICAL_HUB`, held to this one by its tests).
 */
export const CANONICAL_HUB = "wss://api.droppen.app";

/**
 * The API origin a site's pages may name besides their own: droppen.app's
 * hosts call `wss://api.droppen.app` (its `https://` form is the HTTP API),
 * cross-origin (`docs/hub-api/README.md`, "Hosts"). `null` for any other hub,
 * which is held to its own origin and whatever --hub-origin names.
 */
export function siteApiOrigin(site) {
  const host = new URL(site).hostname.toLowerCase();
  return host === "droppen.app" || host.endsWith(".droppen.app") ? CANONICAL_HUB : null;
}

/**
 * Why the marker's origin is not acceptable, or `null`. The marker decides
 * where the page signs in and sends every hub request, so a byte-identical
 * page pointed at another hub is not the page it claims to be. No marker is
 * fine: that page talks to no hub at all.
 */
export function markerProblem(origin, accepted) {
  if (origin === null || accepted.includes(origin.toLowerCase())) return null;
  return `the page is pointed at the hub ${origin}, not ${accepted.join(" or ")} (pass --hub-origin ${origin} if that is intended)`;
}

/** The shell's inline scripts' CSP hashes, found as the hub finds them. */
export function inlineHashes(html) {
  const out = [];
  let rest = html.toString("utf8");
  for (;;) {
    const start = rest.indexOf("<script");
    if (start < 0) break;
    const openEnd = rest.indexOf(">", start);
    if (openEnd < 0) break;
    const close = rest.indexOf("</script>", openEnd + 1);
    if (close < 0) break;
    if (!rest.slice(start, openEnd).includes("src=")) {
      out.push(`'sha256-${createHash("sha256").update(rest.slice(openEnd + 1, close)).digest("base64")}'`);
    }
    rest = rest.slice(close + "</script>".length);
  }
  return out;
}

/**
 * External `<script src="…">` URLs in `html` whose origin differs from
 * `pageUrl`'s: none of the attested pages load scripts from another origin,
 * so any found on a page that failed the byte check explain what was added.
 */
export function externalScripts(html, pageUrl) {
  const base = new URL(pageUrl);
  const text = Buffer.isBuffer(html) ? html.toString("utf8") : String(html);
  const found = [];
  const seen = new Set();
  let i = 0;
  while (i < text.length) {
    const lt = text.indexOf("<", i);
    if (lt < 0) break;
    if (text.startsWith("<!--", lt)) {
      const end = text.indexOf("-->", lt + 4);
      i = end < 0 ? text.length : end + 3;
      continue;
    }
    if (!/^<script(?=[\s/>])/i.test(text.slice(lt, lt + 8))) {
      i = lt + 1;
      continue;
    }
    // Walk the opening tag's attributes, respecting quotes so `>` inside a value does not end the tag.
    let pos = lt + 7;
    let src = null;
    while (pos < text.length) {
      while (pos < text.length && /\s/.test(text[pos])) pos++;
      if (pos >= text.length || text[pos] === ">") {
        pos++;
        break;
      }
      if (text[pos] === "/") {
        pos++;
        continue;
      }
      const nameStart = pos;
      while (pos < text.length && !/[\s=/>]/.test(text[pos])) pos++;
      const name = text.slice(nameStart, pos).toLowerCase();
      while (pos < text.length && /\s/.test(text[pos])) pos++;
      let value = null;
      if (text[pos] === "=") {
        pos++;
        while (pos < text.length && /\s/.test(text[pos])) pos++;
        const quote = text[pos];
        if (quote === '"' || quote === "'") {
          const end = text.indexOf(quote, pos + 1);
          if (end < 0) {
            value = text.slice(pos + 1);
            pos = text.length;
          } else {
            value = text.slice(pos + 1, end);
            pos = end + 1;
          }
        } else {
          const valStart = pos;
          while (pos < text.length && !/[\s>]/.test(text[pos])) pos++;
          value = text.slice(valStart, pos);
        }
      }
      if (name === "src" && src === null && value !== null) src = value.trim().replaceAll("&amp;", "&");
    }
    if (src) {
      try {
        const resolved = new URL(src, base);
        if (resolved.origin !== base.origin && !seen.has(resolved.href)) {
          seen.add(resolved.href);
          found.push(resolved.href);
        }
      } catch {
        // Ignore unparseable URLs; the sha256 mismatch still fails the page.
      }
    }
    // Skip past the matching `</script>` so strings inside inline scripts are not scanned.
    const rest = text.slice(pos);
    const close = /<\/script\b[^>]*>/i.exec(rest);
    i = close ? pos + close.index + close[0].length : pos;
  }
  return found;
}

/**
 * The policies of a header (comma-separated, each enforced), each as its
 * directives: lowercase name → sources. A repeated directive is ignored: the
 * first one counts.
 */
function policiesOf(header) {
  return header.split(",").map((policy) => {
    const directives = new Map();
    for (const [name, ...values] of policy.split(";").map((d) => d.trim().split(/\s+/)).filter((d) => d[0])) {
      if (!directives.has(name.toLowerCase())) directives.set(name.toLowerCase(), values);
    }
    return directives;
  });
}

/**
 * Which directive governs each kind of script, most specific first (CSP 3):
 * `<script>` elements and inline event-handler attributes.
 */
const SCRIPT_DIRECTIVES = {
  "script elements": ["script-src-elem", "script-src", "default-src"],
  "script attributes": ["script-src-attr", "script-src", "default-src"],
};

/**
 * Whether the policy (one header, possibly several comma-separated policies)
 * lets a page run anything but the site's own files and the pages' own inline
 * scripts. Every policy is enforced, so for each kind of script one policy
 * strict enough is enough.
 */
export function scriptPolicy(header, allowedHashes) {
  if (!header) return { ok: false, note: "no Content-Security-Policy header: nothing limits which scripts the page runs" };
  const allowed = (source) => ["'self'", "'none'"].includes(source.toLowerCase()) || allowedHashes.includes(source);
  const restricted = new Set();
  const problems = new Set();
  for (const directives of policiesOf(header)) {
    for (const [kind, chain] of Object.entries(SCRIPT_DIRECTIVES)) {
      const name = chain.find((n) => directives.has(n));
      if (!name) {
        problems.add(`a policy leaves ${kind} unrestricted`);
        continue;
      }
      const extra = directives.get(name).filter((source) => !allowed(source));
      if (extra.length) problems.add(`${name} lets ${kind} come from ${extra.join(" ")}`);
      else restricted.add(kind);
    }
  }
  if (Object.keys(SCRIPT_DIRECTIVES).every((kind) => restricted.has(kind)))
    return { ok: true, note: `scripts run only from 'self' and the pages' ${allowedHashes.length} inline script(s)` };
  return { ok: false, note: [...problems].join("; ") };
}

/**
 * What else every page's policy must hold to 'self' or 'none', with the
 * directive that governs it first: who may frame the page (`frame-ancestors`
 * has no fallback; another site's frame could lay the signed-in page under
 * its own) and plugin content (`<object>`, `<embed>`).
 */
const LOCKED_DIRECTIVES = {
  "framing by another site": ["frame-ancestors"],
  "plugin content": ["object-src", "default-src"],
};

/**
 * The whole verdict on a page's policy header: its scripts ([`scriptPolicy`])
 * and [`LOCKED_DIRECTIVES`]; a page without a policy fails. As with scripts,
 * one enforced policy strict enough is enough.
 */
export function pagePolicy(header, allowedHashes) {
  const scripts = scriptPolicy(header, allowedHashes);
  if (!header) return scripts;
  const problems = scripts.ok ? [] : [scripts.note];
  const policies = policiesOf(header);
  for (const [kind, chain] of Object.entries(LOCKED_DIRECTIVES)) {
    const loose = new Set();
    let restricted = false;
    for (const directives of policies) {
      const name = chain.find((n) => directives.has(n));
      if (!name) continue;
      const extra = directives.get(name).filter((source) => !["'self'", "'none'"].includes(source.toLowerCase()));
      if (extra.length) loose.add(`${name} ${extra.join(" ")}`);
      else restricted = true;
    }
    if (!restricted) problems.push(loose.size ? `${[...loose].join("; ")} allows ${kind}` : `no ${chain.join(" or ")} limits ${kind}`);
  }
  if (problems.length) return { ok: false, note: problems.join("; ") };
  return { ok: true, note: `${scripts.note}; framing and plugin content limited to 'self'` };
}

/**
 * Verdict on `/plugin-frame.html`'s CSP (`docs/plugins/cloud.md` §2):
 * must force an opaque sandboxed origin (`sandbox allow-scripts`, never
 * `allow-same-origin`), forbid direct network access (`connect-src 'none'`),
 * forbid plugin objects (`object-src`/`default-src 'none'`), and restrict
 * framing to `'self'` or `'none'`.
 */
export function pluginFramePolicy(header) {
  if (!header) return { ok: false, note: "no Content-Security-Policy header on /plugin-frame.html" };
  const policies = policiesOf(header);
  const problems = [];

  const sandboxed = policies.some((d) => {
    const vals = d.get("sandbox");
    if (!vals) return false;
    const tokens = vals.map((v) => v.toLowerCase());
    return !tokens.includes("allow-same-origin");
  });
  if (!sandboxed) problems.push("sandbox without allow-same-origin is required");

  const noConnect = policies.some((d) => {
    const name = ["connect-src", "default-src"].find((n) => d.has(n));
    if (!name) return false;
    const vals = d.get(name).map((v) => v.toLowerCase());
    return vals.length === 1 && vals[0] === "'none'";
  });
  if (!noConnect) problems.push("connect-src 'none' is required");

  const noObject = policies.some((d) => {
    const name = ["object-src", "default-src"].find((n) => d.has(n));
    if (!name) return false;
    const vals = d.get(name).map((v) => v.toLowerCase());
    return vals.length === 1 && vals[0] === "'none'";
  });
  if (!noObject) problems.push("object-src 'none' (or default-src 'none') is required");

  const framedOnlyBySelf = policies.some((d) => {
    const vals = d.get("frame-ancestors");
    if (!vals || !vals.length) return false;
    return vals.every((v) => ["'self'", "'none'"].includes(v.toLowerCase()));
  });
  if (!framedOnlyBySelf) problems.push("frame-ancestors must be 'self' or 'none'");

  if (problems.length) return { ok: false, note: problems.join("; ") };
  return { ok: true, note: "sandboxed opaque origin with connect-src 'none' and frame-ancestors 'self'" };
}

/**
 * The service worker's integrity table in `sw.js` (web/build/service-worker.ts
 * writes it): `{assets: {"/assets/…": sha256}, shell, scripts}` — `scripts`,
 * the CSP sources of the shell's inline scripts its offline shell is served
 * with — or `null` when the worker has none (a build from before it checked
 * its cache). scripts/web-manifest.mjs reads it the same way.
 */
export function workerTable(text) {
  const assets = /^const INTEGRITY = (\{.*\});$/m.exec(text);
  const shell = /^const SHELL_SHA256 = "([0-9a-f]*)";$/m.exec(text);
  const scripts = /^const SHELL_SCRIPTS = (\[.*\]);$/m.exec(text);
  if (!assets || !shell || !scripts) return null;
  let table, sources;
  try {
    table = JSON.parse(assets[1]);
    sources = JSON.parse(scripts[1]);
  } catch {
    return null;
  }
  if (!table || typeof table !== "object" || Array.isArray(table) || Object.values(table).some((v) => typeof v !== "string")) return null;
  if (!Array.isArray(sources) || sources.some((v) => typeof v !== "string")) return null;
  return { assets: table, shell: shell[1], scripts: sources };
}

/**
 * Where the worker's table disagrees with the manifest's files: every file
 * under `assets/` listed with its sha256, nothing else, `index.html` as the
 * shell, and (given the attested shell's bytes, `shellHtml`) its inline
 * scripts as the shell's own. `[]` when it agrees.
 */
export function workerProblems(table, files, shellHtml, { build = false } = {}) {
  const out = [];
  const assets = new Map(files.filter((f) => f.path.startsWith("assets/")).map((f) => [`/${f.path}`, f.sha256]));
  for (const [path, sha] of assets) {
    if (!Object.hasOwn(table.assets, path)) out.push(`sw.js does not list ${path}`);
    else if (table.assets[path] !== sha) out.push(`sw.js lists ${path} as ${table.assets[path]}, ${build ? "the file is" : "the manifest has"} ${sha}`);
  }
  for (const path of Object.keys(table.assets)) if (!assets.has(path)) out.push(`sw.js lists ${path}, ${build ? "which is not in the build" : "which the manifest does not"}`);
  const shell = files.find((f) => f.path === "index.html")?.sha256 ?? null;
  if (table.shell !== shell) out.push(`sw.js has the shell as ${table.shell || "(none)"}, ${build ? "" : "the manifest's "}index.html is ${shell ?? "missing"}`);
  if (shellHtml !== undefined) {
    const want = inlineHashes(shellHtml);
    if (JSON.stringify(table.scripts) !== JSON.stringify(want)) out.push(`sw.js allows the shell's inline scripts ${table.scripts.join(" ") || "(none)"}, index.html has ${want.join(" ") || "none"}`);
  }
  return out;
}

async function pool(items, limit, work) {
  const results = new Array(items.length);
  let next = 0;
  await Promise.all(
    Array.from({ length: Math.min(limit, items.length) }, async () => {
      while (next < items.length) {
        const i = next++;
        results[i] = await work(items[i]);
      }
    }),
  );
  return results;
}

/**
 * The attested manifest for a site that says it serves `served` (or the one
 * named), with its attestation checked: `{manifest, source, attestation,
 * failures, tag, olderThan}`; `{none, latest}` when no release has it, and
 * `{older, latest}` when only a release other than the latest has it (unless
 * --allow-older). The same for every site that says the same, so it is
 * worked out once a run (`memo`).
 */
function attested(opts, served, memo) {
  const key = opts.manifest || opts.release ? "named" : `digest ${served}`;
  if (!memo.has(key)) memo.set(key, findAttested(opts, served, memo));
  return memo.get(key);
}

async function findAttested(opts, served, memo) {
  const failures = [];
  let manifestBytes, bundleBytes, source;
  let tag = null;
  let missing = null;
  let olderThan = null;
  if (opts.manifest) {
    manifestBytes = /^https?:\/\//.test(opts.manifest) ? await download(opts.manifest) : readFileSync(opts.manifest);
    if (!manifestBytes) throw new Unchecked(`${opts.manifest}: not found`);
    bundleBytes = opts.bundle ? readFileSync(opts.bundle) : null;
    source = opts.manifest;
  } else {
    const { match: found, latest } = await releaseManifest(opts, served, memo);
    if (!found) return { none: true, latest };
    // Every release's build stays attested: one that is not the latest's is
    // a site still serving an earlier release, without what came after it.
    if (latest && found.tag !== latest) {
      if (!opts.allowOlder) return { older: found.tag, latest };
      olderThan = latest;
    }
    ({ tag, bytes: manifestBytes } = found);
    bundleBytes = await download(`${GITHUB}/${opts.repo}/releases/download/${encodeURIComponent(tag)}/${BUNDLE_ASSET}`);
    source = `release ${tag} of ${opts.repo}`;
    // No bundle of its own: the signed copy of its manifest, from the signer repository.
    if (!bundleBytes && opts.signerRepo !== opts.repo) {
      const copy = await signedCopy(opts, tag, found.manifest?.digest);
      if (copy.failure) failures.push(copy.failure);
      else if (copy.missing) missing = copy.missing;
      else {
        ({ manifestBytes, bundleBytes } = copy);
        source = `release ${tag} of ${opts.signerRepo}, the signed manifest of ${source}`;
      }
    }
  }
  const manifest = checkManifest(JSON.parse(manifestBytes.toString("utf8")), source);
  // A release manifest came anonymously from a public repository, where every
  // release is attested: not checking it is a failure unless asked otherwise.
  const requireAttestation = opts.requireAttestation || (!opts.allowUnattested && (!opts.manifest || Boolean(opts.bundle)));
  const attestation = attest(opts, manifestBytes, bundleBytes, tag);
  if (!bundleBytes && missing) attestation.note = `not checked: ${missing}`;
  if (attestation.failed) failures.push(`attestation ${attestation.note}`);
  else if (requireAttestation && !attestation.ok)
    failures.push(`attestation ${attestation.note}${opts.manifest ? "" : " (--allow-unattested accepts that)"}`);
  return { manifest, source, attestation, failures, tag, olderThan };
}

async function main(argv) {
  const opts = parseArgs(argv);
  if (opts.help) {
    console.log(readFileSync(new URL(import.meta.url), "utf8").split("\n").filter((l) => l.startsWith("//")).map((l) => l.slice(3)).join("\n"));
    return 0;
  }
  console.log(`droppen web integrity check`);
  const memo = new Map();
  const outcomes = [];
  for (const site of opts.sites) {
    let code;
    try {
      code = await checkSite(opts, site, memo);
    } catch (error) {
      if (!(error instanceof Unchecked)) throw error;
      console.log(`\ncould not check ${site}: ${error.message}`);
      code = 2;
    }
    outcomes.push({ site, code });
  }
  if (opts.sites.length > 1) {
    const said = { 0: "PASS", 1: "FAIL", 2: "could not check" };
    console.log(`\nsummary:`);
    for (const { site, code } of outcomes) console.log(`  ${said[code].padEnd(15)} ${site}`);
  }
  const codes = outcomes.map((o) => o.code);
  return codes.includes(1) ? 1 : codes.includes(2) ? 2 : 0;
}

/**
 * Whether `site` is to be held to the manifest's site host files. droppen.app's
 * own hosts do not get to choose; any other is one when `/` serves the site's
 * front page.
 */
async function isSiteHost(site, manifest) {
  if (!manifest.site || site === APP_HOST) return false;
  if (site === SITE_HOST) return true;
  const sent = await get(`${site}/`, { headers: { accept: PAGE_ACCEPT } }).catch((error) => {
    if (error instanceof Unchecked) throw error;
    return null;
  });
  return sent !== null && sha256(unmark(sent.body).body) === manifest.site.files.find((f) => f.path === "index.html").sha256;
}

/** Check one site: 0 pass, 1 fail; throws `Unchecked` when it cannot be checked. */
async function checkSite(opts, site, memo) {
  const failures = [];
  const notes = [];
  console.log(`\n  site:        ${site}`);

  // 1. Which build the site says it serves — or, for a host that sends
  // everything on to another site of this run, which build that one serves.
  let info = null;
  try {
    info = await get(`${site}${BUILD_INFO}`, { json: true, optional: true });
  } catch (error) {
    if (error instanceof Unchecked) throw error;
    const to = followed(error) ? checkedRedirect(error.location, site, BUILD_INFO, opts.sites) : null;
    if (!to) notes.push(`${BUILD_INFO}: ${error.message}`);
    else {
      notes.push(`${BUILD_INFO} redirects to ${to}: the build that one serves`);
      info = await get(`${to}${BUILD_INFO}`, { json: true, optional: true }).catch((e) => {
        if (e instanceof Unchecked) throw e;
        notes.push(`${to}${BUILD_INFO}: ${e.message}`);
        return null;
      });
    }
  }
  const reported = info?.web?.digest;
  const served = typeof reported === "string" && /^sha256:[0-9a-f]{64}$/.test(reported) ? reported : null;
  if (info && reported !== undefined && !served) notes.push(`${BUILD_INFO}: ${JSON.stringify(reported)} is not a build digest`);
  const commit = typeof info?.commit === "string" ? info.commit : null;
  console.log(`  serves:      ${served ? `${served} (${info.web.files} files)` : "(not reported)"}${commit ? `, built from ${commit}` : ""}`);

  // 2. The attested manifest to compare with. A site that does not say which
  // build it serves is held to the latest release's, file by file.
  if (!served && !opts.manifest && !opts.release) notes.push("the site does not say which build it serves: its files are compared with the latest release's");
  const found = await attested(opts, served, memo);
  if (found.none) {
    console.log(`  manifest:    neither the latest release ${found.latest} nor any of the last ${opts.releases} releases of ${opts.repo} has ${served}`);
    console.log(
      `\nFAIL: ${site} serves a build no release attests.${commit ? ` To check it anyway, build ${commit} yourself (docs/web-integrity.md) and pass --manifest.` : ""}`,
    );
    return 1;
  }
  if (found.older) {
    console.log(`  manifest:    release ${found.older} of ${opts.repo} has ${served}; the latest release is ${found.latest}`);
    console.log(
      `\nFAIL: ${site} serves the web app of release ${found.older}, not that of the latest release ${found.latest}. To check it against ${found.older} anyway, pass --allow-older (or --release ${found.older}).`,
    );
    return 1;
  }
  const { manifest, source, attestation, olderThan } = found;
  if (olderThan) notes.push(`release ${found.tag} is not the latest release, ${olderThan}: checked against it because of --allow-older`);
  failures.push(...found.failures);
  console.log(`  manifest:    ${source}: ${manifest.digest}${manifest.commit ? `, commit ${manifest.commit}` : ""}`);
  if (served && served !== manifest.digest) failures.push(`the site says it serves ${served}, not the manifest's ${manifest.digest}`);
  if (commit && manifest.commit && !manifest.commit.startsWith(commit) && !commit.startsWith(manifest.commit))
    notes.push(`the site was built from ${commit}, the manifest from ${manifest.commit}: the same web app if the digests agree`);
  console.log(`  attestation: ${attestation.note}`);

  // 3. Every file, as served now: the worker also as a browser's update
  // check fetches it, and the shell at every route a host serves it on.
  const shell = manifest.files.find((f) => f.path === "index.html");
  const swFile = manifest.files.find((f) => f.path === "sw.js");
  const asSite = await isSiteHost(site, manifest);
  if (asSite) console.log(`  role:        a site host: every public page is a file of its own (${manifest.site.digest})`);
  const checks = asSite ? siteChecks(manifest) : [
    ...manifest.files.map((f) => ({ url: `/${f.path.split("/").map(encodeURIComponent).join("/")}`, want: f, isShell: f.path === "index.html" })),
    ...(swFile ? [{ url: "/sw.js", want: swFile, isShell: false, asWorker: true }] : []),
    ...SHELL_ROUTES.map((route) => ({ url: route, want: shell, isShell: true, route: true })),
  ];
  const accepted = [siteHubOrigin(site), siteApiOrigin(site), ...opts.hubOrigins].filter(Boolean);
  const retiring = sha256(RETIRING_WORKER);
  const policies = [];
  const attestedPages = [];
  const markerFailures = [];
  const origins = new Set();
  const markerNames = new Map();
  const redirects = new Map();
  let matched = 0;
  const workers = new Set();
  let worker = null;
  let attestedShell;
  // `/index.html` answered with `/` on this site (indexToRoot), and the shell
  // `/` served here when it is the attested one: settled once every check is in.
  let indexRedirected = false;
  let rootShell;
  // The same on a site host, for every page's file: the page each was sent to, and the pages served as attested.
  const sentToPage = new Map();
  const pagesServed = new Set();
  const results = await pool(checks, 6, async (c) => {
    const label = c.asWorker ? `${c.url} (Service-Worker: script)` : c.url;
    const isPage = Boolean(c.isShell || c.elsewhere || c.want?.path.endsWith(".html"));
    const headers = c.asWorker ? { "service-worker": "script" } : isPage ? { accept: PAGE_ACCEPT } : {};
    let got;
    try {
      got = await get(`${site}${c.url}`, { status: c.missing ? 404 : 200, headers });
    } catch (error) {
      if (error instanceof Unchecked) return `unreachable ${label}: ${error.message}`;
      // A route a static server does not answer is not a different shell.
      if (c.route && error.status === 404) {
        notes.push(`${c.url}: 404, not checked`);
        return null;
      }
      // The shell's file name sent to `/` on this site: checked as that route, below.
      if (!asSite && !c.route && followed(error) && indexToRoot(error.location, site, c.url)) {
        indexRedirected = true;
        return null;
      }
      const at = asSite && !c.page && followed(error) ? fileToPage(error.location, site, c.url) : null;
      if (at) {
        sentToPage.set(c.url, at);
        return null;
      }
      if (c.missing && error.status === 200) return `${label}: HTTP 200 for an address that is none (it must be a 404)`;
      // Sent on to the same path on another site of this run: checked there.
      // A site host sends on the app's routes only: what else it has is its own to serve, and no other site is asked for it.
      const to = followed(error) && (!asSite || c.elsewhere) ? checkedRedirect(error.location, site, c.url, opts.sites) : null;
      if (to) {
        if (c.elsewhere) {
          // An answer there that is not the app's own page (sent on once more, or back; not there at all) is one no check reads.
          try {
            await get(`${to}${c.url}`, { headers: { accept: PAGE_ACCEPT } });
          } catch (there) {
            if (there instanceof Unchecked) return `unreachable ${label}: ${there.message}`;
            return `${label}: sent on to ${to}, which does not answer it itself: ${there.message}`;
          }
        }
        redirects.set(to, (redirects.get(to) ?? 0) + 1);
        return null;
      }
      const why = followed(error) ? (asSite && !c.elsewhere ? " (this host's own to serve)" : " (not the same path on another site this run checks)") : error.status >= 300 && error.status < 400 ? " (a status browsers do not follow: they show its own body)" : "";
      return `${label}: ${error.message}${why}`;
    }
    if (c.elsewhere) return `${label}: served here (a site host sends the app's routes on to the app's)`;
    let body = got.body;
    const page = c.isShell || c.want.path.endsWith(".html");
    if (page) policies.push({ url: c.url, frame: c.want.path === "plugin-frame.html", header: got.headers.get("content-security-policy") });
    let wrongHub = null;
    if (c.isShell) {
      const unmarked = unmark(body);
      body = unmarked.body;
      if (unmarked.origin) {
        origins.add(unmarked.origin);
        if (unmarked.marker) markerNames.set(unmarked.origin, unmarked.marker);
      }
      wrongHub = markerProblem(unmarked.origin, accepted);
    }
    const hash = sha256(body);
    // A host that holds no app retires the worker instead: that one, exactly.
    if (c.want.path === "sw.js" && hash === retiring) {
      workers.add("the retiring");
      matched++;
      return null;
    }
    const same = hash === c.want.sha256;
    if (same && page && c.want.path !== "plugin-frame.html") attestedPages.push(body);
    if (same && !wrongHub && c.page) pagesServed.add(c.url);
    if (same && c.want.path === "sw.js") {
      worker = body;
      workers.add("the app's");
    }
    if (same && c.want.path === "index.html" && !c.route) attestedShell = body;
    if (same && !wrongHub && c.route && c.url === "/") rootShell = body;
    if (wrongHub) markerFailures.push(`${c.url}: ${wrongHub}`);
    if (same) matched++;
    if (same) return null;
    const injected = page ? externalScripts(body, `${site}${c.url}`) : [];
    const extra = injected.length ? `; unexpected external <script>: ${injected.join(", ")}` : "";
    return `${label}: sha256 ${hash}, attested ${c.want.sha256}${c.isShell ? " (after removing the hub marker)" : ""}${extra}`;
  });
  const differing = results.filter(Boolean);
  if (indexRedirected) {
    if (rootShell) {
      matched++;
      attestedShell ??= rootShell;
      notes.push("/index.html redirects to / on this site, which serves the attested shell");
    } else differing.push("/index.html: redirects to / on this site, which does not serve the attested shell");
  }
  for (const [file, page] of sentToPage) {
    if (pagesServed.has(page)) matched++;
    else differing.push(`${file}: redirects to ${page} on this site, which does not serve the attested page`);
  }
  if (sentToPage.size) notes.push(`${sentToPage.size} pages' file names redirect to the pages' addresses on this site, checked there`);
  failures.push(...differing, ...markerFailures.sort());
  const sent = [...redirects.values()].reduce((a, b) => a + b, 0);
  const what = asSite
    ? `${checks.filter((c) => !c.page && !c.asWorker && !c.missing && !c.elsewhere).length} files, ${checks.filter((c) => c.page).length} pages at their addresses, the 404 page, the worker as a browser updates it, ${APP_ROUTES.length} routes of the app`
    : `${manifest.files.length} files, the worker as a browser updates it, ${SHELL_ROUTES.length} shell routes`;
  const elsewhere = sent ? `${sent} redirect to ${[...redirects.keys()].join(", ")}, checked there` : "";
  console.log(
    `  files:       ${matched} of ${checks.length} match${elsewhere ? `, ${elsewhere}` : ""} (${what})`,
  );
  if (origins.size) {
    const found = new Map();
    for (const origin of origins) {
      const name = markerNames.get(origin);
      found.set(name, [...(found.get(name) ?? []), origin]);
    }
    console.log(`  marker:      ${[...found].map(([name, list]) => `${name} ${list.join(", ")}`).join("; ")}`);
  }

  // The worker's integrity table: what it lets out of the browser's cache.
  if (worker) {
    const table = workerTable(worker.toString("utf8"));
    if (!table) {
      // Its cache is then whatever a page or an earlier delivery put there, served as it is.
      failures.push("sw.js has no integrity table: the service worker would serve whatever is in the browser's cache, unchecked");
      console.log(`  worker:      sw.js has no integrity table`);
    } else {
      const problems = workerProblems(table, manifest.files, attestedShell);
      failures.push(...problems);
      console.log(`  worker:      ${problems.length ? `sw.js disagrees with the manifest in ${problems.length} place(s)` : `sw.js lists ${Object.keys(table.assets).length} assets and the shell, as the manifest has them`}`);
    }
  }
  if (workers.has("the retiring"))
    console.log(`  worker:      /sw.js is ${workers.size > 1 ? "the app's worker or " : ""}the retiring worker (it empties this host's caches and unregisters itself)`);

  // Every page's policy, read against the attested pages' inline scripts
  // (unknown when no page matched, and then the pages have failed already).
  if (attestedPages.length) {
    const hashes = [...new Set(attestedPages.flatMap(inlineHashes))];
    const verdicts = policies
      .sort((a, b) => a.url.localeCompare(b.url))
      .map((p) => ({
        ...p,
        ...(p.frame ? pluginFramePolicy(p.header) : pagePolicy(p.header, hashes)),
      }));
    for (const v of verdicts.filter((v) => !v.ok)) failures.push(`${v.url}: Content-Security-Policy: ${v.note}`);
    const good = verdicts.filter((v) => v.ok);
    console.log(`  policy:      ${good.length} of ${verdicts.length} pages${good.length ? `: ${[...new Set(good.map((v) => v.note))].join("; ")}` : ""}`);
  } else console.log(`  policy:      not checked: ${policies.length ? "no served page matched" : "no page served here"}`);

  for (const n of notes) console.log(`  note:        ${n}`);
  if (failures.length) {
    console.log(`\nFAIL: ${site} does not serve the attested build:`);
    for (const f of failures) console.log(`  - ${f}`);
    return 1;
  }
  console.log(
    `\nPASS: every file ${site} served just now is byte-identical to ${source}${olderThan ? ` (not the latest release, ${olderThan})` : ""}${attestation.ok ? ", whose attestation checks out" : " (attestation not checked)"}${elsewhere ? `; ${elsewhere}` : ""}.`,
  );
  return 0;
}

// Run as a program (through a symlink too, e.g. macOS /tmp), not when imported.
if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) {
  main(process.argv.slice(2)).then(
    (code) => (process.exitCode = code),
    (error) => {
      console.error(`\ncould not check: ${error.message}`);
      process.exitCode = 2;
    },
  );
}
