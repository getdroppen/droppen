import fs from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";

export const MIME_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".webmanifest": "application/manifest+json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".wasm": "application/wasm",
  ".woff2": "font/woff2",
  ".woff": "font/woff",
  ".ttf": "font/ttf",
  ".txt": "text/plain; charset=utf-8",
  ".map": "application/json; charset=utf-8",
};

/**
 * Start a loopback-only static file server on an ephemeral port (`127.0.0.1:0`).
 *
 * @param {string} rootDir Absolute path to the directory to serve.
 * @param {object} [options]
 * @param {boolean} [options.cache=true] Cache file contents in memory.
 * @param {boolean} [options.spaFallback=false] Fall back to `index.html` on missing paths.
 * @param {Record<string, string>} [options.headers] Extra response headers (e.g. CSP, Cache-Control).
 */
export async function startStaticServer(rootDir, options = {}) {
  const {
    cache = true,
    spaFallback = false,
    headers = { "Cache-Control": "public, max-age=3600" },
  } = options;
  const resolvedRoot = path.resolve(rootDir);
  const fileCache = cache ? new Map() : null;

  const readFileEntry = async (filePath) => {
    if (fileCache?.has(filePath)) return fileCache.get(filePath);
    const body = await fs.readFile(filePath);
    const type = MIME_TYPES[path.extname(filePath).toLowerCase()] ?? "application/octet-stream";
    const entry = { body, type };
    fileCache?.set(filePath, entry);
    return entry;
  };

  const server = createServer(async (req, res) => {
    try {
      const urlPath = new URL(req.url ?? "/", "http://127.0.0.1").pathname;
      let decoded;
      try {
        decoded = decodeURIComponent(urlPath);
      } catch {
        res.statusCode = 400;
        res.end("bad request");
        return;
      }
      const rel = decoded === "/" && spaFallback ? "index.html" : decoded.replace(/^\/+/, "");
      let filePath = path.resolve(resolvedRoot, rel);
      const inside = filePath === resolvedRoot || filePath.startsWith(resolvedRoot + path.sep);
      if (!inside) {
        if (!spaFallback) {
          res.statusCode = 403;
          res.end();
          return;
        }
        filePath = path.join(resolvedRoot, "index.html");
      }

      let entry;
      try {
        const stat = await fs.stat(filePath);
        if (stat.isDirectory()) {
          if (!spaFallback) {
            res.statusCode = 404;
            res.end();
            return;
          }
          filePath = path.join(resolvedRoot, "index.html");
        }
        entry = await readFileEntry(filePath);
      } catch {
        if (!spaFallback) {
          res.statusCode = 404;
          res.end();
          return;
        }
        filePath = path.join(resolvedRoot, "index.html");
        entry = await readFileEntry(filePath);
      }

      res.setHeader("Content-Type", entry.type);
      for (const [k, v] of Object.entries(headers)) res.setHeader(k, v);
      res.end(entry.body);
    } catch {
      res.statusCode = 404;
      res.end();
    }
  });

  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const addr = server.address();
  if (!addr || typeof addr === "string") {
    throw new Error("Failed to bind static file server");
  }
  const baseUrl = `http://127.0.0.1:${addr.port}`;
  return {
    server,
    baseUrl,
    base: `${baseUrl}/`,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}
