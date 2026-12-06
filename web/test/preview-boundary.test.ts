// Verifies scripts/check-preview-boundary.mjs against both the real repository
// tree and synthetic scratch trees with forbidden reverse imports, type escape
// hatches, and non-synthetic emails.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
// @ts-expect-error — plain .mjs script without .d.ts
import { checkPreviewBoundary } from "../../scripts/check-preview-boundary.mjs";

function makeTree(files: Record<string, string>): string {
  const root = mkdtempSync(join(tmpdir(), "droppen-preview-boundary-"));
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

test("flags reverse imports from web/src into web/fixtures or web/preview", () => {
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
