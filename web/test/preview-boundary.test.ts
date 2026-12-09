// Verifies scripts/check-preview-boundary.mjs and web/build/preview-isolation.ts
// against the real repository tree and synthetic scratch trees covering every
// reverse-import bypass form, type escape hatch, and non-synthetic email.
import tailwindcss from "@tailwindcss/vite";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { build as viteBuild, type ResolvedConfig } from "vite";
// @ts-expect-error — plain .mjs script without .d.ts
import { checkPreviewBoundary } from "../../scripts/check-preview-boundary.mjs";
import { guardPreviewIsolation } from "../build/preview-isolation";

function makeTree(files: Record<string, string>): string {
  // Resolve macOS `/var` -> `/private/var` symlink so Vite/Rollup paths agree with `root`.
  const root = realpathSync(mkdtempSync(join(tmpdir(), "droppen-preview-boundary-")));
  for (const [relPath, content] of Object.entries(files)) {
    mkdirSync(dirname(join(root, relPath)), { recursive: true });
    writeFileSync(join(root, relPath), content);
  }
  return root;
}

test("the real repository tree has zero preview boundary violations", () => {
  const problems: string[] = checkPreviewBoundary(resolve(import.meta.dirname, "../.."));
  assert.deepEqual(problems, []);
});

test("flags standard relative reverse imports from web/src into web/fixtures or web/preview", () => {
  const root = makeTree({
    "web/src/ok.ts": 'import { cn } from "./lib/cn";\nexport const x = cn("a");\n',
    "web/src/bad-static.ts": 'import { createMockServer } from "../fixtures/mock-transport";\n',
    "web/src/features/bad-deep.ts": 'const p = import("../../preview/url-state");\n',
    "web/src/bad-export.ts": 'export { getScenario } from "../fixtures/scenarios";\n',
    "web/src/bad-require.ts": 'const m = require("../preview/storage-isolation");\n',
  });
  try {
    const problems: string[] = checkPreviewBoundary(root);
    assert.equal(problems.length, 4, problems.join("\n"));
    assert.ok(problems.some((p) => p.includes("bad-static.ts")));
    assert.ok(problems.some((p) => p.includes("bad-deep.ts")));
    assert.ok(problems.some((p) => p.includes("bad-export.ts")));
    assert.ok(problems.some((p) => p.includes("bad-require.ts")));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("flags every bypass form: @/ alias traversal, root-absolute paths, import.meta.glob, template import(), new URL(), CSS @import/@source/url(), and .jsx/.cjs/.cts/.mjs", () => {
  const cases: Array<[string, Record<string, string>]> = [
    [
      "@/ alias traversal",
      { "web/src/alias-bypass.ts": 'import { createMockServer } from "@/../fixtures/mock-transport";\n' },
    ],
    [
      "root-absolute /fixtures/ import",
      { "web/src/root-fixtures.ts": 'import "/fixtures/mock-transport";\n' },
    ],
    [
      "root-absolute /preview/ CSS import",
      { "web/src/root-preview.ts": 'import "/preview/preview.css";\n' },
    ],
    [
      "import.meta.glob single string",
      { "web/src/glob-single.ts": 'export const mods = import.meta.glob("../fixtures/**/*.ts", { eager: true });\n' },
    ],
    [
      "import.meta.glob array with alias and root path",
      { "web/src/glob-array.ts": 'export const mods = import.meta.glob(["@/lib/*.ts", "/preview/*.tsx"]);\n' },
    ],
    [
      "template literal dynamic import()",
      { "web/src/template-import.ts": "export const load = (n: string) => import(`../fixtures/${n}`);\n" },
    ],
    [
      "new URL(..., import.meta.url)",
      { "web/src/new-url.ts": 'export const u = new URL("../preview/preview.css", import.meta.url);\n' },
    ],
    [
      "CSS @import",
      { "web/src/bad.css": '@import "../preview/preview.css";\n' },
    ],
    [
      "CSS @import url() root-absolute",
      { "web/src/bad-root.css": '@import url("/preview/preview.css");\n' },
    ],
    [
      "CSS positive @source",
      { "web/src/bad-source.css": '@source "../fixtures";\n' },
    ],
    [
      "CSS url()",
      { "web/src/bad-url.css": '.x { background: url("../preview/dot.svg"); }\n' },
    ],
    [
      ".jsx file",
      { "web/src/bad.jsx": 'import { PreviewBar } from "../preview/preview-bar";\nexport default PreviewBar;\n' },
    ],
    [
      ".cjs file",
      { "web/src/bad.cjs": 'module.exports = require("../fixtures/datasets/common");\n' },
    ],
    [
      ".cts file",
      { "web/src/bad.cts": 'import { createClock } from "@/../fixtures/datasets/common";\nexport { createClock };\n' },
    ],
    [
      ".mjs file",
      { "web/src/bad.mjs": 'export * from "/fixtures/scenarios/meta";\n' },
    ],
  ];

  for (const [label, files] of cases) {
    const root = makeTree(files);
    try {
      const problems: string[] = checkPreviewBoundary(root);
      assert.ok(problems.length > 0, `expected checkPreviewBoundary to catch bypass: ${label}`);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  // Positive control: `@source not` exclusions and normal `@/` imports remain valid.
  const okRoot = makeTree({
    "web/src/index.css": '@import "tailwindcss";\n@source not "../fixtures";\n@source not "../preview";\n',
    "web/src/ok.ts": 'import { cn } from "@/lib/cn";\nexport const x = cn("a");\n',
  });
  try {
    assert.deepEqual(checkPreviewBoundary(okRoot), []);
  } finally {
    rmSync(okRoot, { recursive: true, force: true });
  }
});

test("guardPreviewIsolation Vite plugin fails build on fixtures/preview modules and ignores web/src", () => {
  const webRoot = resolve(import.meta.dirname, "..");
  const plugin = guardPreviewIsolation();

  const configResolved = plugin.configResolved;
  assert.equal(typeof configResolved, "function");
  (configResolved as (config: ResolvedConfig) => void)({ root: webRoot } as ResolvedConfig);

  const loadErrors: string[] = [];
  const loadCtx = {
    error(msg: string) {
      loadErrors.push(msg);
      throw new Error(msg);
    },
  };
  const loadHook = plugin.load as (this: typeof loadCtx, id: string) => unknown;

  // Normal production source passes cleanly.
  assert.equal(loadHook.call(loadCtx, join(webRoot, "src/main.tsx")), null);
  assert.equal(loadHook.call(loadCtx, "\0virtual:tailwind"), null);

  // Fixture and preview modules (including with Vite query strings) fail loudly.
  assert.throws(
    () => loadHook.call(loadCtx, `${join(webRoot, "fixtures/mock-transport.ts")}?v=123`),
    /preview-isolation/,
  );
  assert.throws(
    () => loadHook.call(loadCtx, `${join(webRoot, "preview/preview.css")}?inline`),
    /preview-isolation/,
  );
  assert.equal(loadErrors.length, 2);

  // generateBundle also catches any module id in the Rollup graph.
  const bundleHook = plugin.generateBundle as (this: {
    getModuleIds: () => Iterable<string>;
    error: (msg: string) => never;
  }) => void;
  assert.doesNotThrow(() =>
    bundleHook.call({
      getModuleIds: () => [join(webRoot, "src/main.tsx"), "\0virtual:entry"],
      error(msg: string) {
        throw new Error(msg);
      },
    }),
  );
  assert.throws(
    () =>
      bundleHook.call({
        getModuleIds: () => [join(webRoot, "src/main.tsx"), join(webRoot, "preview/bootstrap.tsx")],
        error(msg: string) {
          throw new Error(msg);
        },
      }),
    /preview-isolation/,
  );
});

test("guardPreviewIsolation blocks new URL, CSS @import/url(), and Worker injections in real Vite builds", async () => {
  const baseFiles: Record<string, string> = {
    "index.html": '<!doctype html><html><body><script type="module" src="/src/main.ts"></script></body></html>\n',
    "preview/leak.css": ".preview-leak { color: red; }\n",
    "preview/dot.svg": '<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"></svg>\n',
    "preview/large.svg": `<svg xmlns="http://www.w3.org/2000/svg"><!-- ${"x".repeat(5000)} --></svg>\n`,
    "preview/leak-worker.ts": 'self.postMessage("preview-worker");\n',
    "fixtures/leak.ts": 'export const leaked = "from-fixture";\n',
  };

  async function runIsolatedBuild(extraFiles: Record<string, string>) {
    const root = makeTree({ ...baseFiles, ...extraFiles });
    try {
      await viteBuild({
        root,
        configFile: false,
        logLevel: "silent",
        resolve: {
          alias: [{ find: "@", replacement: join(root, "src") }],
        },
        worker: {
          format: "es",
          plugins: () => [guardPreviewIsolation({ webRoot: root })],
        },
        plugins: [guardPreviewIsolation({ webRoot: root }), tailwindcss()],
        build: { write: false },
      });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  // Positive control: clean production entry builds cleanly with Tailwind + worker guard enabled.
  await assert.doesNotReject(() =>
    runIsolatedBuild({
      "src/index.css": ".ok { color: green; }\n",
      "src/main.ts": 'import "./index.css";\nexport const ok = true;\n',
    }),
  );

  const injectionCases: Array<[string, Record<string, string>]> = [
    [
      "new URL inlineable asset (<4 KiB)",
      { "src/main.ts": 'export const u = new URL("../preview/dot.svg", import.meta.url).href;\n' },
    ],
    [
      "new URL emitted asset (>4 KiB)",
      { "src/main.ts": 'export const u = new URL("../preview/large.svg", import.meta.url).href;\n' },
    ],
    [
      "CSS @import relative",
      {
        "src/index.css": '@import "../preview/leak.css";\n.app { color: blue; }\n',
        "src/main.ts": 'import "./index.css";\n',
      },
    ],
    [
      "CSS nested @import",
      {
        "src/nested.css": '@import "../preview/leak.css";\n',
        "src/index.css": '@import "./nested.css";\n.app { color: blue; }\n',
        "src/main.ts": 'import "./index.css";\n',
      },
    ],
    [
      "CSS url() relative",
      {
        "src/index.css": '.app { background-image: url("../preview/dot.svg"); }\n',
        "src/main.ts": 'import "./index.css";\n',
      },
    ],
    [
      "new Worker pointing directly to web/preview",
      {
        "src/main.ts":
          'export const w = new Worker(new URL("../preview/leak-worker.ts", import.meta.url), { type: "module" });\n',
      },
    ],
    [
      "new Worker in web/src importing web/fixtures",
      {
        "src/ok-worker.ts": 'import { leaked } from "../fixtures/leak";\nself.postMessage(leaked);\n',
        "src/main.ts":
          'export const w = new Worker(new URL("./ok-worker.ts", import.meta.url), { type: "module" });\n',
      },
    ],
  ];

  for (const [label, files] of injectionCases) {
    await assert.rejects(
      () => runIsolatedBuild(files),
      /preview-isolation/,
      `expected real Vite build with guardPreviewIsolation to block: ${label}`,
    );
  }
});

test("flags type escape hatches in web/fixtures while allowing *.typecheck.ts expectations", () => {
  const root = makeTree({
    "web/fixtures/typed-router.typecheck.ts": "// @ts-expect-error — intentional negative test\nconst a: number = 'x';\n",
    "web/fixtures/bad-casts.ts": [
      "export const a = ({} as any);",
      "export const b = ({} as unknown as string);",
      "// @ts-ignore",
      "export const c = 1;",
      "// @ts-expect-error",
      "export const d = 2;",
    ].join("\n"),
  });
  try {
    const problems: string[] = checkPreviewBoundary(root);
    assert.equal(problems.length, 4, problems.join("\n"));
    assert.ok(problems.some((p) => p.includes("as any")));
    assert.ok(problems.some((p) => p.includes("as unknown as")));
    assert.ok(problems.some((p) => p.includes("@ts-ignore")));
    assert.ok(problems.some((p) => p.includes("@ts-expect-error")));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("flags non-synthetic emails in web/fixtures and web/preview", () => {
  const root = makeTree({
    "web/fixtures/ok.ts": 'export const emails = ["alex@example.test", "ops@team.example.com", "qa@demo.test"];\n',
    "web/fixtures/leak.ts": 'export const email = "person@realcompany.org";\n',
    "web/preview/leak.tsx": 'export const label = "contact@gmail.com";\n',
  });
  try {
    const problems: string[] = checkPreviewBoundary(root);
    assert.equal(problems.length, 2, problems.join("\n"));
    assert.ok(problems.some((p) => p.includes("web/fixtures/leak.ts") && p.includes("person@realcompany.org")));
    assert.ok(problems.some((p) => p.includes("web/preview/leak.tsx") && p.includes("contact@gmail.com")));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
