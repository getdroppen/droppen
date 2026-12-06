import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { existsSync, renameSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, type Plugin } from "vite";
import { BUILD_TARGET } from "../build/target";

const webRoot = fileURLToPath(new URL("..", import.meta.url));
const previewEntry = fileURLToPath(new URL("./index.html", import.meta.url));
const previewOutDir = fileURLToPath(new URL("../dist-preview", import.meta.url));

const INTERNAL_PREFIXES = ["/@", "/src/", "/preview/", "/fixtures/", "/node_modules/", "/__vite"];
const FILE_EXT = /\.[a-z0-9]+$/i;

/**
 * Serve `web/preview/index.html` for all SPA routes during `vite dev` while
 * keeping Vite's root at `web/` so `@tailwindcss/vite` scans `web/src`
 * identically to production. In `vite build`, promote `preview/index.html` to
 * `dist-preview/index.html` and strip any copied production `sw.js`.
 */
function previewEntryPlugin(): Plugin {
  let outDir = previewOutDir;
  return {
    name: "droppen-preview-entry",
    configResolved(config) {
      outDir = config.build.outDir;
    },
    configureServer(server) {
      server.middlewares.use((req, _res, next) => {
        if ((req.method !== "GET" && req.method !== "HEAD") || !req.url) {
          next();
          return;
        }
        const parsed = new URL(req.url, "http://127.0.0.1");
        const pathname = parsed.pathname;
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
      if (existsSync(nestedHtml)) {
        renameSync(nestedHtml, join(outDir, "index.html"));
        rmSync(join(outDir, "preview"), { recursive: true, force: true });
      }
      // Never ship the production service worker in a static preview bundle.
      rmSync(join(outDir, "sw.js"), { force: true });
    },
  };
}

export default defineConfig({
  root: webRoot,
  publicDir: join(webRoot, "public"),
  plugins: [react(), tailwindcss(), previewEntryPlugin()],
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
