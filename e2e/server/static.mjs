// The static hosts: `dist` + the `_headers` file the build wrote, applied the
// way a static host (Cloudflare Pages) applies it. The specs assert on these
// headers, so the server must serve the file rather than a hardcoded policy.
import { existsSync, readFileSync, statSync } from "node:fs";
import { extname, join, normalize, resolve, sep } from "node:path";
import { MIME_TYPES } from "../../scripts/lib/static-server.mjs";

/**
 * A Cloudflare `_headers` file: a path pattern on a line of its own, then its
 * headers indented, `! <name>` for one to take off again. Blank lines end a
 * rule. Patterns here are `/*`, an exact path, or `/<dir>/*`.
 */
export function parseHeaders(text) {
  const rules = [];
  let current = null;
  for (const line of String(text).split("\n")) {
    if (!line.trim()) {
      current = null;
      continue;
    }
    if (/^\s/.test(line)) {
      const off = /^\s+!\s*(\S+)\s*$/.exec(line);
      const match = /^\s+([^:]+):\s*(.*)$/.exec(line);
      if (off && current) current.off.push(off[1]);
      else if (match && current) current.headers[match[1].trim()] = match[2].trim();
      continue;
    }
    current = { pattern: line.trim(), headers: {}, off: [] };
    rules.push(current);
  }
  return rules;
}

export function patternMatches(pattern, pathname) {
  if (pattern === "/*") return true;
  if (pattern.endsWith("/*")) {
    const base = pattern.slice(0, -1);
    return pathname === base.slice(0, -1) || pathname.startsWith(base);
  }
  return pathname === pattern;
}

/**
 * Every header `pathname` is sent, by lowercase name. As Cloudflare does it,
 * each rule that matches adds its own: a name set twice carries both values,
 * unless the later rule takes the earlier one off first.
 */
export function headersFor(rules, pathname) {
  const headers = {};
  for (const rule of rules) {
    if (!patternMatches(rule.pattern, pathname)) continue;
    for (const name of rule.off) delete headers[name.toLowerCase()];
    for (const [name, value] of Object.entries(rule.headers)) {
      const key = name.toLowerCase();
      headers[key] = key in headers ? `${headers[key]}, ${value}` : value;
    }
  }
  return headers;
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
    const headers = headersFor(rules, decoded);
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
    const out = { "content-type": type, "cache-control": "no-store", ...headers };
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
