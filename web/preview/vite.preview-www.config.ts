import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import {
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, type Plugin } from "vite";
import { katexWoff2Only } from "../build/katex-woff2";
import { phosphorTrim } from "../build/phosphor-trim";
import { BUILD_TARGET } from "../build/target";
import { PREVIEW_HEADERS_FILE, PREVIEW_ROBOTS_TXT } from "./headers";

const webRoot = fileURLToPath(new URL("..", import.meta.url));
const previewWwwEntry = fileURLToPath(new URL("./www.html", import.meta.url));
const previewWwwOutDir = fileURLToPath(new URL("../dist-preview-www", import.meta.url));
const faviconSource = join(webRoot, "public/favicon.svg");
const tourSourceDir = join(webRoot, "public/tour");

const INTERNAL_PREFIXES = ["/@", "/src/", "/preview/", "/node_modules/", "/__vite"];
const FILE_EXT = /\.[a-z0-9]+$/i;
const FLAT_WEBP_NAME = /^[a-zA-Z0-9][a-zA-Z0-9._-]*\.webp$/;

/**
 * Isolated public website preview bundle (`web/dist-preview-www`).
 *
 * `publicDir` is disabled so production PWA/hub assets (`sw.js`,
 * `manifest.webmanifest`, `.well-known`, `splash/`, `og.png`, production
 * `robots.txt`, `plugin-frame.html`) can never leak into the preview bundle.
 * Only `favicon.svg` and flat `public/tour/*.webp` regular files are copied
 * alongside the byte-exact preview `_headers` and `robots.txt`.
 */
function previewWwwEntryPlugin(): Plugin {
  let outDir = previewWwwOutDir;
  return {
    name: "droppen-preview-www-entry",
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

        if (pathname === "/favicon.svg" && existsSync(faviconSource)) {
          res.statusCode = 200;
          res.setHeader("content-type", "image/svg+xml");
          res.end(readFileSync(faviconSource));
          return;
        }

        if (pathname.startsWith("/tour/")) {
          const fileName = pathname.slice("/tour/".length);
          if (FLAT_WEBP_NAME.test(fileName) && !fileName.startsWith(".") && !fileName.startsWith("_")) {
            const fullPath = join(tourSourceDir, fileName);
            if (existsSync(fullPath) && lstatSync(fullPath).isFile()) {
              res.statusCode = 200;
              res.setHeader("content-type", "image/webp");
              res.end(readFileSync(fullPath));
              return;
            }
          }
          res.statusCode = 404;
          res.end("Not Found");
          return;
        }

        if (pathname === "/" || pathname === "/index.html") {
          req.url = `/preview/www.html${parsed.search}`;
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
          req.url = `/preview/www.html${parsed.search}`;
        }
        next();
      });
    },
    closeBundle() {
      const nestedHtml = join(outDir, "preview/www.html");
      const indexPath = join(outDir, "index.html");
      if (existsSync(nestedHtml)) {
        renameSync(nestedHtml, indexPath);
        rmSync(join(outDir, "preview"), { recursive: true, force: true });
      }
      if (existsSync(faviconSource)) {
        copyFileSync(faviconSource, join(outDir, "favicon.svg"));
      }

      if (!existsSync(tourSourceDir) || !lstatSync(tourSourceDir).isDirectory()) {
        throw new Error(`website preview requires flat .webp assets under ${tourSourceDir}`);
      }
      const tourOutDir = join(outDir, "tour");
      mkdirSync(tourOutDir, { recursive: true });
      let copiedTourCount = 0;
      for (const entry of readdirSync(tourSourceDir).sort()) {
        if (entry.startsWith(".") || entry.startsWith("_")) continue;
        if (!entry.toLowerCase().endsWith(".webp")) continue;
        const srcPath = join(tourSourceDir, entry);
        const st = lstatSync(srcPath);
        if (st.isSymbolicLink() || !st.isFile()) continue;
        copyFileSync(srcPath, join(tourOutDir, entry));
        copiedTourCount += 1;
      }
      if (copiedTourCount === 0) {
        throw new Error(`website preview found no flat .webp files under ${tourSourceDir}`);
      }

      // Enforce the exact same locked-down static-host headers and crawler block.
      writeFileSync(join(outDir, "_headers"), PREVIEW_HEADERS_FILE);
      writeFileSync(join(outDir, "robots.txt"), PREVIEW_ROBOTS_TXT);

      if (existsSync(indexPath)) {
        const html = readFileSync(indexPath, "utf8");
        if (/name\s*=\s*["'](?:droppen-hub|rh-hub)["']/i.test(html)) {
          throw new Error("website preview index.html must not contain a hub meta tag");
        }
        if (!/<meta\s+name=["']robots["']\s+content=["']noindex,\s*nofollow["']/i.test(html)) {
          throw new Error(
            'website preview index.html must include <meta name="robots" content="noindex, nofollow" />',
          );
        }
      }
    },
  };
}

export default defineConfig({
  root: webRoot,
  publicDir: false,
  plugins: [phosphorTrim(), react(), tailwindcss(), katexWoff2Only(), previewWwwEntryPlugin()],
  worker: { format: "es" },
  resolve: {
    alias: [{ find: "@", replacement: join(webRoot, "src") }],
  },
  build: {
    target: BUILD_TARGET,
    outDir: previewWwwOutDir,
    emptyOutDir: true,
    rollupOptions: {
      input: previewWwwEntry,
    },
  },
  server: {
    port: Number(process.env.DROPPEN_PREVIEW_WWW_PORT ?? 5182),
  },
});
