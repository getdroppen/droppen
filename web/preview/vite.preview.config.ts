import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { copyFileSync, existsSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, type Plugin } from "vite";
import { katexWoff2Only } from "../build/katex-woff2";
import { phosphorTrim } from "../build/phosphor-trim";
import { BUILD_TARGET } from "../build/target";
import { PREVIEW_HEADERS_FILE, PREVIEW_ROBOTS_TXT } from "./headers";

const webRoot = fileURLToPath(new URL("..", import.meta.url));
const previewEntry = fileURLToPath(new URL("./index.html", import.meta.url));
const previewOutDir = fileURLToPath(new URL("../dist-preview", import.meta.url));
const faviconSource = join(webRoot, "public/favicon.svg");

const INTERNAL_PREFIXES = ["/@", "/src/", "/preview/", "/fixtures/", "/node_modules/", "/__vite"];
const FILE_EXT = /\.[a-z0-9]+$/i;

/**
 * Serve `web/preview/index.html` for all SPA routes during `vite dev` while
 * keeping Vite's root at `web/` so `@tailwindcss/vite` scans `web/src`
 * identically to production. `publicDir` is disabled so production PWA/landing
 * assets (`sw.js`, `manifest.webmanifest`, `.well-known`, `tour/`, `splash/`,
 * `og.png`) can never leak into `web/dist-preview`; only `favicon.svg` is
 * served in dev and copied into the built bundle.
 */
function previewEntryPlugin(): Plugin {
  let outDir = previewOutDir;
  return {
    name: "droppen-preview-entry",
    configResolved(config) {
      outDir = config.build.outDir;
    },
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        if ((req.method !== "GET" && req.method !== "HEAD") || !req.url) {
          next();
          return;
        }
        const parsed = new URL(req.url, "http://127.0.0.1");
        const pathname = parsed.pathname;
        // Fail loudly if an unintercepted /api/* request ever reaches the dev server
        // instead of returning 200 text/html index.html.
        if (pathname === "/api" || pathname.startsWith("/api/")) {
          res.statusCode = 404;
          res.setHeader("content-type", "application/json");
          res.end(
            JSON.stringify({
              error: "preview_api_unintercepted",
              path: pathname,
              message: "Preview serves /api/* in memory via MockTransport; this request bypassed the mock.",
            }),
          );
          return;
        }
        if (pathname === "/favicon.svg" && existsSync(faviconSource)) {
          res.statusCode = 200;
          res.setHeader("content-type", "image/svg+xml");
          res.end(readFileSync(faviconSource));
          return;
        }
        if (pathname === "/" || pathname === "/index.html" || pathname === "/preview" || pathname === "/preview/") {
          req.url = `/preview/index.html${parsed.search}`;
          next();
          return;
        }
        if (INTERNAL_PREFIXES.some((prefix) => pathname.startsWith(prefix))) {
          next();
          return;
        }
        if (FILE_EXT.test(pathname)) {
          next();
          return;
        }
        const accept = req.headers.accept ?? "";
        if (accept.includes("text/html") || accept.includes("*/*") || accept === "") {
          req.url = `/preview/index.html${parsed.search}`;
        }
        next();
      });
    },
    closeBundle() {
      const nestedHtml = join(outDir, "preview/index.html");
      const indexPath = join(outDir, "index.html");
      if (existsSync(nestedHtml)) {
        renameSync(nestedHtml, indexPath);
        rmSync(join(outDir, "preview"), { recursive: true, force: true });
      }
      if (existsSync(faviconSource)) {
        copyFileSync(faviconSource, join(outDir, "favicon.svg"));
      }

      // Enforce locked-down static-host headers and block search engine indexing.
      writeFileSync(join(outDir, "_headers"), PREVIEW_HEADERS_FILE);
      writeFileSync(join(outDir, "robots.txt"), PREVIEW_ROBOTS_TXT);

      if (existsSync(indexPath)) {
        const html = readFileSync(indexPath, "utf8");
        if (/name\s*=\s*["'](?:droppen-hub|rh-hub)["']/i.test(html)) {
          throw new Error("preview index.html must not contain a hub meta tag");
        }
        if (!/<meta\s+name=["']robots["']\s+content=["']noindex,\s*nofollow["']/i.test(html)) {
          throw new Error('preview index.html must include <meta name="robots" content="noindex, nofollow" />');
        }
      }
    },
  };
}

export default defineConfig({
  root: webRoot,
  publicDir: false,
  plugins: [phosphorTrim(), react(), tailwindcss(), katexWoff2Only(), previewEntryPlugin()],
  worker: { format: "es" },
  resolve: {
    alias: [{ find: "@", replacement: join(webRoot, "src") }],
  },
  build: {
    target: BUILD_TARGET,
    outDir: previewOutDir,
    emptyOutDir: true,
    rollupOptions: {
      input: previewEntry,
    },
  },
  server: {
    port: Number(process.env.DROPPEN_PREVIEW_PORT ?? 5181),
  },
});
