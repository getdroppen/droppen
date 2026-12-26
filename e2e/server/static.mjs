// The static hosts: `dist` + the `_headers` and `_redirects` files the build
// wrote, applied the way a static host (Cloudflare) applies them. The specs
// assert on these headers, so the server must serve the file rather than a
// hardcoded policy.
import { existsSync, readFileSync, statSync } from "node:fs";
import { extname, join, normalize, resolve, sep } from "node:path";
import { MIME_TYPES } from "../../scripts/lib/static-server.mjs";

/**
 * The rules of a Cloudflare `_headers` file, in the order they run: a path
 * pattern, then its headers, `! <name>` for one to take off again. A name set
 * twice carries both values, two blocks for one pattern are one rule, and the
 * rules run in the order of their patterns' bytes, not the file's
 * (https://developers.cloudflare.com/workers/static-assets/headers/).
 *
 * A line it cannot read is an error, as it is for a deploy: `!Name`, say,
 * without the space. Patterns here are a path with one `*` at most.
 */
export function parseHeaders(text) {
  const rules = new Map();
  let rule;
  for (const raw of String(text).split("\n")) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;
    if (/^(\/|\S+:\/\/)/.test(line)) {
      if (/\*.*\*|:/.test(line)) throw new Error(`_headers: a pattern this server does not read: ${line}`);
      rule = rules.get(line) ?? { pattern: line, headers: {}, off: [] };
      rules.set(line, rule);
      continue;
    }
    if (!rule) throw new Error(`_headers: no path before this line: ${line}`);
    const off = /^! ([^\s:]+)$/.exec(line);
    const set = /^([^\s:]+)\s*:\s*(.+)$/.exec(line);
    if (off) rule.off.push(off[1].toLowerCase());
    else if (set) add(rule.headers, set[1].toLowerCase(), set[2]);
    else throw new Error(`_headers: expected a colon-separated header pair: ${line}`);
  }
  return [...rules.values()].sort((a, b) => Buffer.compare(Buffer.from(a.pattern), Buffer.from(b.pattern)));
}

function add(headers, name, value) {
  headers[name] = name in headers ? `${headers[name]}, ${value}` : value;
}

export function patternMatches(pattern, pathname) {
  const [before, after] = pattern.split("*");
  if (after === undefined) return pathname === pattern;
  return pathname.length >= before.length + after.length && pathname.startsWith(before) && pathname.endsWith(after);
}

/**
 * Every header `pathname` is sent, by lowercase name: the host's own
 * (`defaults`), then what each rule that matches takes off and adds. A rule's
 * value replaces a default, and joins what an earlier rule set.
 */
export function headersFor(rules, pathname, defaults = {}) {
  const own = { ...defaults };
  const headers = {};
  for (const rule of rules) {
    if (!patternMatches(rule.pattern, pathname)) continue;
    for (const name of rule.off) {
      delete own[name];
      delete headers[name];
    }
    for (const [name, value] of Object.entries(rule.headers)) add(headers, name, value);
  }
  return { ...own, ...headers };
}

/**
 * What a Cloudflare `_redirects` file says of `pathname`: the first line that
 * names it. `/<dir>/*` is everything under it, `:splat` in the target is what
 * the `*` stood for; status 200 serves the target in the path's place.
 */
export function redirectFor(text, pathname) {
  for (const line of String(text).split("\n")) {
    const [from, to, status = "302"] = line.trim().split(/\s+/);
    if (!to || !patternMatches(from, pathname)) continue;
    return { to: to.replace(":splat", pathname.slice(from.length - 1)), status: Number(status) };
  }
  return null;
}

/**
 * `root` as its host serves it. A dist with a `404.html` is the site role's:
 * every page is a file of its own, asked for without its `.html` (with it, it
 * is a redirect there), and any other path is a 404 with that page. One
 * without is a single-page app.
 */
export function createStatic(root) {
  const rootPath = resolve(root);
  const own = (name) => (existsSync(join(rootPath, name)) ? readFileSync(join(rootPath, name), "utf8") : "");
  const rules = parseHeaders(own("_headers"));
  const redirects = own("_redirects");
  const notFound = join(rootPath, "404.html");
  /** What only the host itself reads is no file it serves. */
  const has = (file) => existsSync(file) && ![join(rootPath, "_headers"), join(rootPath, "_redirects")].includes(file);

  return function serve(req, res, pathname) {
    let decoded;
    try {
      decoded = decodeURIComponent(pathname);
    } catch {
      res.writeHead(400);
      return res.end("bad path");
    }
    const redirect = redirectFor(redirects, pathname);
    if (redirect && redirect.status !== 200) {
      res.writeHead(redirect.status, { location: `${redirect.to}${new URL(req.url, "http://x").search}` });
      return res.end();
    }
    if (redirect) decoded = redirect.to;
    if (existsSync(notFound) && decoded.endsWith(".html") && existsSync(join(rootPath, normalize(decoded)))) {
      res.writeHead(307, { location: `${decoded.slice(0, -".html".length).replace(/^\/index$/, "/")}${new URL(req.url, "http://x").search}` });
      return res.end();
    }
    let file = normalize(join(rootPath, decoded));
    if (!file.startsWith(rootPath + sep) && file !== rootPath) {
      res.writeHead(403);
      return res.end("outside the root");
    }
    if (existsSync(file) && statSync(file).isDirectory()) file = join(file, "index.html");
    let status = 200;
    if (!has(file) && existsSync(notFound)) {
      status = existsSync(`${file}.html`) ? 200 : 404;
      file = status === 200 ? `${file}.html` : notFound;
    }
    if (!has(file)) {
      // SPA navigations get the shell; a missing asset is a 404.
      if (extname(decoded)) {
        res.writeHead(404, { "content-type": "text/plain" });
        return res.end("not found");
      }
      file = join(rootPath, "index.html");
      if (!existsSync(file)) {
        res.writeHead(404);
        return res.end("not found");
      }
    }
    const type = MIME_TYPES[extname(file).toLowerCase()] ?? "application/octet-stream";
    // One header per name: a rule's `Content-Type` must replace the extension
    // guess, not sit beside it (a duplicate content-type makes
    // `res.headers.get("content-type")` useless to the page, which then ignores
    // `/.well-known/droppen-hub` and runs in single mode).
    const out = headersFor(rules, decoded, { "content-type": type, "cache-control": "no-store" });
    let body;
    try {
      body = readFileSync(file);
    } catch {
      res.writeHead(500);
      return res.end("unreadable");
    }
    res.writeHead(status, out);
    if (req.method === "HEAD") return res.end();
    res.end(body);
  };
}
