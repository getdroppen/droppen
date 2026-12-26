import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { build, type InlineConfig, type Plugin, type Rollup } from "vite";
import type * as Prerender from "../src/site/prerender";
import type { Reader } from "../src/site/reader";
import { type CloudConfig, headersFile, markShell } from "./cloud-mode";
import { phosphorTrim } from "./phosphor-trim";
import { guardPreviewIsolation } from "./preview-isolation";
import { inlineScriptSources } from "./service-worker";
import { fold } from "./site-fold";
import { pageHead, replaceOne, shareCard } from "./site-head";
import { redirectsFile, robotsFile, sitemapFile } from "./site-paths";
import { BUILD_TARGET } from "./target";
import { collect, NOTICES_FILE, recorder } from "./third-party-notices.mjs";
import { vendorChunk } from "./vendor-chunks";

/**
 * The pages of a site host (`DROPPEN_WEB_MODE=cloud DROPPEN_WEB_ROLE=site`,
 * `www.`): added to the finished build of every other host, which this never
 * touches. Its files are all still there, byte for byte, but the four a site
 * host answers for itself: `index.html`, `robots.txt`, `sw.js`, `_headers`.
 *
 * - `index.html`, `download.html`, …: every public page, drawn in English at
 *   build time, with a `<head>` of its own (`site-head.ts`). What depends on
 *   the reader is drawn for each and shown to the right one before anything is
 *   painted (`site-fold.ts`, `src/site/reader.ts`).
 * - `assets/site-*`: the script that takes a page over (`src/site/main.tsx`).
 *   It holds the public pages and nothing of the app, so a site host's pages
 *   no longer load the app to show themselves.
 * - `404.html`, `_redirects`, `sitemap.xml`, `robots.txt` (`site-paths.ts`).
 *
 * The same source gives the same bytes, as the rest of the build does:
 * `scripts/web-manifest.mjs --site` lists these files in the manifest and
 * `scripts/verify-web.mjs` checks a site host against them
 * (docs/web-integrity.md).
 */

const webRoot = fileURLToPath(new URL("..", import.meta.url));

/** The pages' chunks as the client build's manifest names them. */
const PAGE_SOURCES: Record<keyof typeof Prerender.PAGE_PATHS, string> = {
  landing: "src/features/landing/landing.tsx",
  download: "src/features/landing/download.tsx",
  pricing: "src/features/landing/pricing.tsx",
  privacy: "src/features/landing/privacy.tsx",
  security: "src/features/landing/security/security.tsx",
  terms: "src/features/landing/terms/terms.tsx",
};

type Hosts = Parameters<typeof Prerender.prepare>[0];

function sharedConfig(hosts: Hosts): InlineConfig {
  return {
    root: webRoot,
    configFile: false,
    // `usePathname` (`features/landing/route.ts`) reads this: only here is a page drawn before its browser.
    mode: "site",
    logLevel: "warn",
    publicDir: false,
    define: {
      "import.meta.env.SITE_HOSTS": JSON.stringify(hosts),
      "import.meta.env.SITE_CARD": JSON.stringify(shareCard(readFileSync(join(webRoot, "index.html"), "utf8"))),
    },
    resolve: { alias: [{ find: "@", replacement: join(webRoot, "src") }] },
  };
}

interface ManifestChunk {
  file: string;
  isEntry?: boolean;
  imports?: string[];
  css?: string[];
}
type Manifest = Record<string, ManifestChunk>;

/** The files of the chunk `key` and everything it imports statically. */
function filesOf(manifest: Manifest, key: string): { scripts: string[]; styles: string[] } {
  const seen = new Set<string>();
  const styles = new Set<string>();
  const visit = (at: string) => {
    if (seen.has(at)) return;
    seen.add(at);
    const chunk = manifest[at];
    if (!chunk) throw new Error(`the site build has no chunk for ${at}`);
    for (const css of chunk.css ?? []) styles.add(css);
    for (const imported of chunk.imports ?? []) visit(imported);
  };
  visit(key);
  return { scripts: [...seen].map((at) => manifest[at]!.file), styles: [...styles] };
}

/** The pages' script and styles, into `outDir`: the shell as built, the manifest, and the npm packages in it. */
async function buildClient(outDir: string, hosts: Hosts): Promise<{ shell: string; manifest: Manifest; packages: string[] }> {
  const seen = recorder();
  const entry: Plugin = {
    name: "droppen-site-entry",
    transformIndexHtml: { order: "pre", handler: (html) => replaceOne(html, /src="\/src\/main\.tsx"/, 'src="/src/site/main.tsx"') },
  };
  const packages: Plugin = { name: "droppen-site-packages", enforce: "post", generateBundle: (_options, bundle) => seen.record(bundle) };
  await build({
    ...sharedConfig(hosts),
    plugins: [entry, guardPreviewIsolation({ webRoot }), phosphorTrim(), react(), tailwindcss(), packages],
    build: {
      target: BUILD_TARGET,
      outDir,
      emptyOutDir: true,
      manifest: true,
      rollupOptions: { output: { manualChunks: vendorChunk, entryFileNames: "assets/site-[name]-[hash].js", chunkFileNames: "assets/site-[name]-[hash].js" } },
    },
  });
  return {
    shell: readFileSync(join(outDir, "index.html"), "utf8"),
    manifest: JSON.parse(readFileSync(join(outDir, ".vite", "manifest.json"), "utf8")) as Manifest,
    packages: collect(webRoot, seen).entries.map((entry) => entry.label),
  };
}

/** `src/site/boot.ts` as one inline script. */
async function buildBoot(hosts: Hosts): Promise<string> {
  const built = (await build({
    ...sharedConfig(hosts),
    build: {
      target: BUILD_TARGET,
      write: false,
      lib: { entry: join(webRoot, "src/site/boot.ts"), formats: ["iife"], name: "boot" },
      // It reads the pages' own functions, which sit beside their hooks: nothing it does not call comes along.
      rollupOptions: { external: ["react", "@phosphor-icons/react"], treeshake: { moduleSideEffects: false } },
    },
  })) as Rollup.RollupOutput[];
  const chunk = built[0]!.output[0];
  const code = chunk.code.trim();
  if (chunk.imports.length > 0) throw new Error(`the site's boot script imports ${chunk.imports.join(", ")}`);
  if (/<\/script|<!--/i.test(code)) throw new Error("the site's boot script cannot be written inline");
  return code;
}

/** `src/site/prerender.tsx`, built into `outDir` and loaded in this process. */
async function buildPrerender(outDir: string, hosts: Hosts): Promise<() => Promise<typeof Prerender>> {
  await build({
    ...sharedConfig(hosts),
    plugins: [phosphorTrim(), react()],
    ssr: { noExternal: true },
    build: {
      target: "node22",
      outDir,
      emptyOutDir: true,
      minify: false,
      ssr: "src/site/prerender.tsx",
      rollupOptions: { output: { entryFileNames: "prerender.mjs", chunkFileNames: "[name]-[hash].mjs" } },
    },
  });
  return () => import(pathToFileURL(join(outDir, "prerender.mjs")).href) as Promise<typeof Prerender>;
}

/** What a browser that gives each `offer` says it is. */
const USER_AGENTS: Record<Reader["offer"], string> = {
  all: "",
  mac: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
  linux: "Mozilla/5.0 (X11; Linux x86_64)",
  windows: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
  phone: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)",
};

/**
 * The few browser objects the public pages read as they draw, for the reader
 * and the page the build says; nothing of this machine, its language least of
 * all. In place only while `run` does.
 */
async function inBrowser<T>(origin: string, run: (visit: (path: string, reader?: Reader) => void) => Promise<T>): Promise<T> {
  let motion: Reader["motion"] = "full";
  const none = () => undefined;
  const location = { origin, host: new URL(origin).host, pathname: "/", search: "", hash: "" };
  const navigator = { userAgent: "", language: "en", languages: ["en"], maxTouchPoints: 0 };
  const stored = new Map<string, string>();
  const localStorage = { getItem: (key: string) => stored.get(key) ?? null, setItem: none, removeItem: none };
  const matchMedia = (query: string) => ({ matches: query.includes("prefers-reduced-motion") && motion === "reduce", addEventListener: none, removeEventListener: none });
  const objects: Record<string, unknown> = { location, navigator, localStorage };
  objects.window = { ...objects, matchMedia, addEventListener: none, removeEventListener: none };
  const before = Object.keys(objects).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(objects)) Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  try {
    return await run((path, reader) => {
      location.pathname = path;
      location.search = reader ? `?os=${reader.os}` : "";
      navigator.userAgent = USER_AGENTS[reader?.offer ?? "all"];
      motion = reader?.motion ?? "full";
      stored.clear();
      if (reader && reader.theme !== "auto") stored.set("rh.theme", reader.theme);
    });
  } finally {
    for (const [key, descriptor] of before) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
}

/** jsdom ships no types; the build needs its parser only. */
async function htmlParser(): Promise<(html: string) => Element> {
  const name: string = "jsdom";
  const { JSDOM } = (await import(name)) as { JSDOM: new (html: string) => { window: { document: Document } } };
  const { document } = new JSDOM("").window;
  return (html) => {
    const root = document.createElement("div");
    root.innerHTML = html;
    return root;
  };
}

/** Copy the client build's assets into `dist`; a file already there under that name must be the same one. */
function addAssets(from: string, dist: string): void {
  for (const name of readdirSync(join(from, "assets")).sort()) {
    const body = readFileSync(join(from, "assets", name));
    const to = join(dist, "assets", name);
    if (existsSync(to) && !readFileSync(to).equals(body)) throw new Error(`the site build has another assets/${name}`);
    writeFileSync(to, body);
  }
}

/** Where a page's file goes: `/` is `index.html`, `/download` is `download.html`, which Cloudflare serves at `/download`. */
function fileOf(path: string): string {
  return path === "/" ? "index.html" : `${path.slice(1)}.html`;
}

export async function writeSite(dist: string, config: CloudConfig): Promise<void> {
  const hosts: Hosts = { origin: config.hubOrigin, app: config.appOrigin, site: config.siteOrigin, apexMode: "app" };
  const work = mkdtempSync(join(tmpdir(), "droppen-site-"));
  try {
    const client = join(work, "client");
    const [{ shell, manifest, packages }, boot, load] = await Promise.all([buildClient(client, hosts), buildBoot(hosts), buildPrerender(join(work, "prerender"), hosts)]);
    const notices = readFileSync(join(dist, NOTICES_FILE), "utf8");
    const unnoticed = packages.filter((label) => !notices.includes(`\n${label}  `));
    if (unnoticed.length > 0) throw new Error(`${NOTICES_FILE} has no entry for ${unnoticed.join(", ")}, which the site's pages bundle`);
    addAssets(client, dist);

    const parse = await htmlParser();
    const pages = await inBrowser(config.siteOrigin, async (visit) => {
      const site = await load();
      await site.prepare(hosts);
      const entry = filesOf(manifest, "index.html");
      const link = (rel: string, file: string) => `<link rel="${rel}" crossorigin href="/${file}">`;
      const first = `<style>${site.readerCss()}</style>\n    <script>${boot}</script>\n    `;
      const drawn = Object.entries(site.PAGE_PATHS).map(([name, path]) => {
        visit(path);
        const { title, description } = site.drawPage();
        const html = fold(
          path,
          (reader) => {
            visit(path, reader);
            return site.drawPage().html;
          },
          site.anyReader(),
          {
            values: site.READER_VALUES,
            attr: site.READER_ATTR,
            token: site.token,
            settle: site.settle,
            parse,
            whole: ["[data-testid=hero-get]", "[data-prefs]", "[data-rail]", "#server [data-orientation]:has(> [role=tablist])"],
            // What the page says it read, which nothing shows; `src/site/main.tsx` says it for the reader.
            ignored: { "main[data-os]": ["data-os", "data-detected"] },
          },
        );
        const lead = parse(html).querySelector("h1 + p")?.textContent;
        const own = filesOf(manifest, PAGE_SOURCES[name as keyof typeof PAGE_SOURCES]);
        const links = [
          ...own.styles.filter((file) => !entry.styles.includes(file)).map((file) => link("stylesheet", file)),
          ...own.scripts.filter((file) => !entry.scripts.includes(file)).map((file) => link("modulepreload", file)),
        ];
        const head = pageHead(shell, { url: `${config.siteOrigin}${path}`, title, description: description ?? lead ?? "" });
        return { path, file: fileOf(path), html: compose(head, first, links, html.replaceAll('loading="eager"', `loading="lazy" ${site.EAGER_ATTR}=""`)) };
      });
      visit("/");
      const missing = site.drawNotFound();
      const head = pageHead(shell, { url: null, title: missing.title, description: missing.description ?? "" });
      return { drawn, missing: withoutScripts(compose(head, "", [], missing.html)) };
    });

    const marked = pages.drawn.map(({ path, file, html }) => ({ path, file, html: markShell(html, config.hubOrigin) }));
    const scripts = inlineScriptSources(marked[0]!.html);
    for (const { file, html } of [...marked, { file: "404.html", html: pages.missing }]) {
      // One policy covers every page: none may run a script the first does not.
      if (inlineScriptSources(html).some((source) => !scripts.includes(source))) throw new Error(`${file} has an inline script index.html does not`);
      mkdirSync(dirname(join(dist, file)), { recursive: true });
      writeFileSync(join(dist, file), html);
    }
    const paths = marked.map(({ path }) => path);
    writeFileSync(join(dist, "_headers"), headersFile(marked[0]!.html, config));
    writeFileSync(join(dist, "_redirects"), redirectsFile(config.appOrigin, paths));
    writeFileSync(join(dist, "sitemap.xml"), sitemapFile(config.siteOrigin, paths));
    writeFileSync(join(dist, "robots.txt"), robotsFile(readFileSync(join(dist, "robots.txt"), "utf8"), config.siteOrigin));
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

/** The page: the head's own first lines before anything the build put there, its links after, and the page drawn. */
function compose(shell: string, first: string, links: string[], body: string): string {
  const at = shell.indexOf('<script type="module"');
  const end = shell.indexOf("</head>");
  if (at < 0 || end < at) throw new Error("the shell has no module script in its head");
  const head = `${shell.slice(0, at)}${first}${shell.slice(at, end).trimEnd()}\n${links.map((link) => `    ${link}\n`).join("")}  `;
  return replaceOne(`${head}${shell.slice(end)}`, /<div id="root"><\/div>/, `<div id="root">${body}</div>`);
}

/** `html` without the module script and what it would load: a page nothing takes over. */
function withoutScripts(html: string): string {
  return html.replace(/\s*<script type="module"[^>]*><\/script>/g, "").replace(/\s*<link rel="modulepreload"[^>]*>/g, "");
}
