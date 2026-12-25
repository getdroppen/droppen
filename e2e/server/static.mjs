// The static hosts: `dist` + the `_headers` file the build wrote, applied the
// way a static host (Cloudflare) applies it. The specs assert on these
// headers, so the server must serve the file rather than a hardcoded policy.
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

export function createStatic(root) {
  const rootPath = resolve(root);
  const headersPath = join(rootPath, "_headers");
  const rules = existsSync(headersPath) ? parseHeaders(readFileSync(headersPath, "utf8")) : [];

  return function serve(req, res, pathname) {
    let decoded;
    try {
      decoded = decodeURIComponent(pathname);
    } catch {
      res.writeHead(400);
      return res.end("bad path");
    }
    let file = normalize(join(rootPath, decoded));
    if (!file.startsWith(rootPath + sep) && file !== rootPath) {
      res.writeHead(403);
      return res.end("outside the root");
    }
    if (existsSync(file) && statSync(file).isDirectory()) file = join(file, "index.html");
    if (!existsSync(file)) {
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
    res.writeHead(200, out);
    if (req.method === "HEAD") return res.end();
    res.end(body);
  };
}
