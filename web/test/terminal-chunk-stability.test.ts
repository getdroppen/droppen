// Terminal lazy-chunk hash stability across app builds: changing app code must
// rehash the entry chunk without changing the filename or bytes of the
// dynamically imported `vendor-xterm` JS/CSS assets, and `@xterm/*` must stay
// strictly out of the boot set.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { resolve } from "node:path";
import test from "node:test";
import react from "@vitejs/plugin-react";
import { build, type Plugin, type Rollup } from "vite";
import { guardBootChunks, vendorChunk } from "../build/vendor-chunks.js";

const webRoot = resolve(import.meta.dirname, "..");

const ENTRY_ID = "\0terminal-stability-entry.tsx";
const RESOLVED_ENTRY_ID = "\0terminal-stability-entry.tsx";

function virtualEntry(buildTag: string): Plugin {
  return {
    name: "test-terminal-stability-entry",
    resolveId(id) {
      if (id === ENTRY_ID) return RESOLVED_ENTRY_ID;
      return null;
    },
    load(id) {
      if (id !== RESOLVED_ENTRY_ID) return null;
      return [
        'import { createRoot } from "react-dom/client";',
        'import { XtermPane } from "@/features/terminals/lazy-xterm-pane";',
        `const BUILD_TAG = ${JSON.stringify(buildTag)};`,
        'createRoot(document.body).render(XtermPane({ id: BUILD_TAG, visible: true }));',
        'console.log(BUILD_TAG);',
        "",
      ].join("\n");
    },
  };
}

interface BuildArtifacts {
  entry: Rollup.OutputChunk;
  chunks: Map<string, Rollup.OutputChunk>;
  files: Map<string, string | Uint8Array>;
  bootChunks: Rollup.OutputChunk[];
}

async function buildTerminalApp(buildTag: string): Promise<BuildArtifacts> {
  const result = (await build({
    root: webRoot,
    configFile: false,
    logLevel: "silent",
    resolve: {
      alias: [{ find: "@", replacement: resolve(webRoot, "src") }],
    },
    plugins: [
      virtualEntry(buildTag),
      react(),
      guardBootChunks(["@xterm/", "src/features/terminals/xterm-kit.ts"]),
    ],
    build: {
      write: false,
      rollupOptions: {
        input: ENTRY_ID,
        output: { manualChunks: vendorChunk },
      },
    },
  })) as Rollup.RollupOutput;

  const chunks = new Map<string, Rollup.OutputChunk>();
  const files = new Map<string, string | Uint8Array>();
  for (const item of result.output) {
    if (item.type === "chunk") {
      chunks.set(item.fileName, item);
      files.set(item.fileName, item.code);
    } else {
      files.set(item.fileName, item.source);
    }
  }

  const entry = [...chunks.values()].find((c) => c.isEntry);
  assert.ok(entry, "entry chunk must exist");

  const boot = new Set<string>();
  const visit = (fileName: string) => {
    const chunk = chunks.get(fileName);
    if (!chunk || boot.has(fileName)) return;
    boot.add(fileName);
    for (const imported of chunk.imports) visit(imported);
  };
  visit(entry.fileName);

  return {
    entry,
    chunks,
    files,
    bootChunks: [...boot].map((f) => chunks.get(f)!),
  };
}

function sha256(content: string | Uint8Array): string {
  return createHash("sha256").update(content).digest("hex");
}

function dynamicTargetsFromBoot(artifacts: BuildArtifacts): Rollup.OutputChunk[] {
  const seen = new Set<string>();
  const out: Rollup.OutputChunk[] = [];
  const visit = (fileName: string) => {
    const chunk = artifacts.chunks.get(fileName);
    if (!chunk || seen.has(fileName)) return;
    seen.add(fileName);
    out.push(chunk);
    for (const imported of chunk.imports) visit(imported);
  };
  for (const bootChunk of artifacts.bootChunks) {
    for (const dyn of bootChunk.dynamicImports) visit(dyn);
  }
  return out;
}

test("terminal dynamic import targets vendor-xterm with identical JS/CSS filenames and bytes across app rebuilds", async () => {
  const buildA = await buildTerminalApp("release-A-initial");
  const buildB = await buildTerminalApp("release-B-app-changed");

  assert.notEqual(buildA.entry.fileName, buildB.entry.fileName, "app code change must rehash the entry chunk");

  // Boot chunks must never include @xterm/* or xterm-kit.ts (JS or CSS).
  for (const [label, artifacts] of [
    ["buildA", buildA],
    ["buildB", buildB],
  ] as const) {
    for (const chunk of artifacts.bootChunks) {
      const xtermModules = Object.keys(chunk.modules).filter(
        (id) => id.includes("/node_modules/@xterm/") || id.endsWith("/src/features/terminals/xterm-kit.ts"),
      );
      assert.deepEqual(xtermModules, [], `${label} boot chunk ${chunk.fileName} must not include xterm modules`);
      const xtermCss = [...(chunk.viteMetadata?.importedCss ?? [])].filter((css) => css.includes("xterm"));
      assert.deepEqual(xtermCss, [], `${label} boot chunk ${chunk.fileName} must not preload xterm CSS`);
    }
  }

  // Dynamic import from the boot graph must hit vendor-xterm directly, with no
  // intermediate xterm-pane chunk and zero external chunk imports.
  const targetsA = dynamicTargetsFromBoot(buildA);
  assert.equal(targetsA.length, 1, `expected a single lazy terminal chunk, got: ${targetsA.map((c) => c.fileName).join(", ")}`);
  const xtermA = targetsA[0]!;
  assert.equal(xtermA.name, "vendor-xterm", `terminal dynamic import must resolve to vendor-xterm, got ${xtermA.fileName}`);
  assert.deepEqual(xtermA.imports, [], "vendor-xterm must have zero static chunk imports");

  const cssA = [...(xtermA.viteMetadata?.importedCss ?? [])].sort();
  assert.equal(cssA.length, 1, `vendor-xterm must emit its xterm stylesheet, got: ${cssA.join(", ")}`);
  assert.match(cssA[0]!, /^assets\/vendor-xterm-.*\.css$/);

  const paneChunksA = [...buildA.chunks.values()].filter((c) => c.name === "xterm-pane");
  assert.deepEqual(paneChunksA, [], "no intermediate xterm-pane chunk should be emitted");

  // Every asset that Build A's page asks for on first terminal open must exist
  // at the exact same path with identical bytes in Build B.
  for (const fileName of [xtermA.fileName, ...cssA]) {
    const contentA = buildA.files.get(fileName);
    const contentB = buildB.files.get(fileName);
    assert.ok(contentA !== undefined, `missing ${fileName} in buildA`);
    assert.ok(contentB !== undefined, `stale-page asset ${fileName} from buildA is missing in buildB`);
    assert.equal(sha256(contentB), sha256(contentA), `${fileName} bytes changed between buildA and buildB`);
  }

  // Build B must resolve its own dynamic import to the exact same files too.
  const targetsB = dynamicTargetsFromBoot(buildB);
  assert.deepEqual(
    targetsB.map((c) => c.fileName),
    targetsA.map((c) => c.fileName),
    "vendor-xterm JS filename must remain identical across app rebuilds",
  );
  assert.deepEqual(
    [...(targetsB[0]!.viteMetadata?.importedCss ?? [])].sort(),
    cssA,
    "vendor-xterm CSS filename must remain identical across app rebuilds",
  );
});
