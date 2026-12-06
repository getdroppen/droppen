// Verifies the isolated PR preview deployment setup:
// 1. web/wrangler.preview.jsonc strict allowlist (no routes/bindings/vars/secrets)
// 2. validatePreviewDist checks (no symlinks, sw.js, hub meta, strict CSP & noindex)
// 3. .github/workflows/web-preview.yml security boundaries, sync with repo policy,
//    and job skip behavior when WEB_PREVIEW_DEPLOY is unset or for fork/Dependabot PRs.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
// @ts-expect-error — plain .mjs script without .d.ts
import { validatePreviewDist, validatePreviewWranglerConfig } from "../../scripts/check-preview-boundary.mjs";
import { PREVIEW_CSP, PREVIEW_HEADERS_FILE, PREVIEW_ROBOTS_TXT } from "../preview/headers";

const REPO_ROOT = resolve(import.meta.dirname, "../..");
const WORKFLOW_PATH = join(REPO_ROOT, ".github/workflows/web-preview.yml");
const WRANGLER_PATH = join(REPO_ROOT, "web/wrangler.preview.jsonc");

function makeDistTree(files: Record<string, string>): string {
  const dir = mkdtempSync(join(tmpdir(), "droppen-preview-dist-"));
  for (const [rel, content] of Object.entries(files)) {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), content);
  }
  return dir;
}

const VALID_INDEX_HTML = [
  "<!doctype html>",
  '<html lang="en">',
  "  <head>",
  '    <meta charset="UTF-8" />',
  '    <meta name="robots" content="noindex, nofollow" />',
  "    <title>Droppen Preview</title>",
  "  </head>",
  "  <body>",
  '    <div id="root"></div>',
  '    <script type="module" src="/assets/index-abc123.js"></script>',
  "  </body>",
  "</html>",
].join("\n");

/** Split top-level `jobs:` entries from `.github/workflows/web-preview.yml`. */
function parseWorkflowJobs(workflow: string): Record<string, string> {
  const jobsIdx = workflow.indexOf("\njobs:\n");
  assert.ok(jobsIdx >= 0, "workflow must define jobs:");
  const body = workflow.slice(jobsIdx + "\njobs:\n".length);
  const jobs: Record<string, string> = {};
  let current: string | null = null;
  let lines: string[] = [];
  for (const line of body.split("\n")) {
    const match = /^  ([a-z0-9-]+):\s*$/.exec(line);
    if (match) {
      if (current) jobs[current] = lines.join("\n");
      current = match[1]!;
      lines = [];
    } else if (current) {
      lines.push(line);
    }
  }
  if (current) jobs[current] = lines.join("\n");
  return jobs;
}

/** Extract the folded `if: >-` expression from a workflow job block. */
function extractJobIf(jobBlock: string): string {
  const match = /^\s{4}if:\s*>-\n((?:\s{6}.+\n)+)/m.exec(jobBlock);
  assert.ok(match, "expected folded job-level if: >- condition");
  return match[1]!
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .join(" ");
}

interface SimulatedContext {
  action: string;
  webPreviewDeploy: string | undefined;
  repository: string;
  headRepoFullName: string | null;
  actor: string;
  prAuthor: string;
}

/** Evaluate a workflow boolean expression made of `&&` comparisons (`==` / `!=`). */
function evalWorkflowIf(expr: string, ctx: SimulatedContext): boolean {
  const lookup = (token: string): string | null => {
    if (token === "null") return null;
    if (token.startsWith("'") && token.endsWith("'")) return token.slice(1, -1);
    switch (token) {
      case "github.event.action":
        return ctx.action;
      case "vars.WEB_PREVIEW_DEPLOY":
        return ctx.webPreviewDeploy ?? "";
      case "github.event.pull_request.head.repo":
        return ctx.headRepoFullName === null ? null : "[repo]";
      case "github.event.pull_request.head.repo.full_name":
        return ctx.headRepoFullName ?? "";
      case "github.repository":
        return ctx.repository;
      case "github.actor":
        return ctx.actor;
      case "github.event.pull_request.user.login":
        return ctx.prAuthor;
      default:
        throw new Error(`Unhandled expression token in test evaluator: ${token}`);
    }
  };

  for (const clause of expr.split("&&").map((c) => c.trim())) {
    const m = /^(.+?)\s*(==|!=)\s*(.+)$/.exec(clause);
    assert.ok(m, `Expected comparison clause, got: ${clause}`);
    const lhs = lookup(m[1]!.trim());
    const op = m[2]!;
    const rhs = lookup(m[3]!.trim());
    const ok = op === "==" ? lhs === rhs : lhs !== rhs;
    if (!ok) return false;
  }
  return true;
}

test("web/wrangler.preview.jsonc satisfies strict preview Worker allowlist", () => {
  const raw = readFileSync(WRANGLER_PATH, "utf8");
  const problems: string[] = validatePreviewWranglerConfig(raw);
  assert.deepEqual(problems, []);
});

test("validatePreviewWranglerConfig rejects routes, bindings, vars, scripts, and wrong Worker name", () => {
  const base = JSON.parse(readFileSync(WRANGLER_PATH, "utf8")) as Record<string, unknown>;

  const forbiddenMutations: Array<[string, Record<string, unknown>]> = [
    ["wrong name", { ...base, name: "droppen-my" }],
    ["routes", { ...base, routes: [{ pattern: "preview.example.test", custom_domain: true }] }],
    ["route", { ...base, route: "preview.example.test/*" }],
    ["main script", { ...base, main: "./worker.ts" }],
    ["vars", { ...base, vars: { API_BASE: "https://api.example.test" } }],
    ["kv_namespaces", { ...base, kv_namespaces: [{ binding: "KV", id: "123" }] }],
    ["d1_databases", { ...base, d1_databases: [{ binding: "DB", database_id: "123" }] }],
    ["r2_buckets", { ...base, r2_buckets: [{ binding: "R2", bucket_name: "b" }] }],
    ["durable_objects", { ...base, durable_objects: { bindings: [] } }],
    ["services", { ...base, services: [{ binding: "SVC", service: "other" }] }],
    ["env", { ...base, env: { staging: {} } }],
    ["assets.binding", { ...base, assets: { ...(base.assets as object), binding: "ASSETS" } }],
    ["non-empty previews", { ...base, previews: { vars: { FOO: "bar" } } }],
    ["wrong assets directory", { ...base, assets: { ...(base.assets as object), directory: "./dist" } }],
  ];

  for (const [label, mutated] of forbiddenMutations) {
    const problems: string[] = validatePreviewWranglerConfig(JSON.stringify(mutated));
    assert.ok(problems.length > 0, `expected violation for ${label}`);
  }
});

test("validatePreviewDist accepts a hardened static preview bundle", () => {
  const dir = makeDistTree({
    "index.html": VALID_INDEX_HTML,
    _headers: PREVIEW_HEADERS_FILE,
    "robots.txt": PREVIEW_ROBOTS_TXT,
    "assets/index-abc123.js": "console.log('preview');\n",
  });
  try {
    const problems: string[] = validatePreviewDist(dir);
    assert.deepEqual(problems, []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("validatePreviewDist rejects service workers, hub meta, symlinks, weakened CSP, and missing noindex", () => {
  const cases: Array<[string, Record<string, string>, string]> = [
    [
      "service worker",
      { "index.html": VALID_INDEX_HTML, _headers: PREVIEW_HEADERS_FILE, "robots.txt": PREVIEW_ROBOTS_TXT, "sw.js": "" },
      "sw.js",
    ],
    [
      "manifest.webmanifest",
      {
        "index.html": VALID_INDEX_HTML,
        _headers: PREVIEW_HEADERS_FILE,
        "robots.txt": PREVIEW_ROBOTS_TXT,
        "manifest.webmanifest": "{}",
      },
      "manifest.webmanifest",
    ],
    [
      ".well-known directory",
      {
        "index.html": VALID_INDEX_HTML,
        _headers: PREVIEW_HEADERS_FILE,
        "robots.txt": PREVIEW_ROBOTS_TXT,
        ".well-known/security.txt": "Contact: mailto:sec@example.test\n",
      },
      ".well-known",
    ],
    [
      "droppen-hub meta",
      {
        "index.html": VALID_INDEX_HTML.replace("<head>", '<head><meta name="droppen-hub" content="wss://hub.example.test" />'),
        _headers: PREVIEW_HEADERS_FILE,
        "robots.txt": PREVIEW_ROBOTS_TXT,
      },
      "meta tag",
    ],
    [
      "inline script",
      {
        "index.html": VALID_INDEX_HTML.replace("</body>", "<script>window.__x = 1;</script></body>"),
        _headers: PREVIEW_HEADERS_FILE,
        "robots.txt": PREVIEW_ROBOTS_TXT,
      },
      "inline <script>",
    ],
    [
      "weakened connect-src CSP",
      {
        "index.html": VALID_INDEX_HTML,
        _headers: PREVIEW_HEADERS_FILE.replace("connect-src 'self'", "connect-src 'self' https://api.droppen.app"),
        "robots.txt": PREVIEW_ROBOTS_TXT,
      },
      "connect-src",
    ],
    [
      "missing X-Robots-Tag",
      {
        "index.html": VALID_INDEX_HTML,
        _headers: PREVIEW_HEADERS_FILE.replace("  X-Robots-Tag: noindex, nofollow\n", ""),
        "robots.txt": PREVIEW_ROBOTS_TXT,
      },
      "X-Robots-Tag",
    ],
    [
      "permissive robots.txt",
      {
        "index.html": VALID_INDEX_HTML,
        _headers: PREVIEW_HEADERS_FILE,
        "robots.txt": "User-agent: *\nDisallow: /dl/\n",
      },
      "robots.txt",
    ],
  ];

  for (const [label, files, expectedSubstring] of cases) {
    const dir = makeDistTree(files);
    try {
      const problems: string[] = validatePreviewDist(dir);
      assert.ok(
        problems.some((p) => p.includes(expectedSubstring)),
        `${label}: expected problem containing "${expectedSubstring}", got: ${problems.join("; ")}`,
      );
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  // Symlink check
  const symlinkDir = makeDistTree({
    "index.html": VALID_INDEX_HTML,
    _headers: PREVIEW_HEADERS_FILE,
    "robots.txt": PREVIEW_ROBOTS_TXT,
  });
  try {
    symlinkSync("/etc/hosts", join(symlinkDir, "leak.txt"));
    const problems: string[] = validatePreviewDist(symlinkDir);
    assert.ok(problems.some((p) => p.includes("symlink")));
  } finally {
    rmSync(symlinkDir, { recursive: true, force: true });
  }
});

test(".github/workflows/web-preview.yml enforces two-job isolation, dedicated token, and synced trusted policy", () => {
  const workflow = readFileSync(WORKFLOW_PATH, "utf8");
  const stripYamlComments = (text: string) =>
    text
      .split("\n")
      .filter((line) => !/^\s*#/.test(line))
      .join("\n");
  const workflowCode = stripYamlComments(workflow);
  const jobs = parseWorkflowJobs(workflow);

  // Trigger, permissions, concurrency, and token isolation.
  assert.ok(!workflowCode.includes("pull_request_target"), "workflow must never use pull_request_target");
  assert.ok(!workflowCode.includes("workflow_run"), "workflow must never use workflow_run");
  assert.ok(/^permissions:\s*\{\}\s*$/m.test(workflowCode), "top-level permissions must be {}");
  assert.ok(
    workflowCode.includes("group: web-preview-pr-${{ github.event.pull_request.number }}") &&
      workflowCode.includes("cancel-in-progress: true"),
    "concurrency must be grouped per PR with cancel-in-progress: true",
  );
  assert.ok(
    !workflowCode.includes("secrets.CLOUDFLARE_API_TOKEN"),
    "production CLOUDFLARE_API_TOKEN secret must never appear in web-preview.yml",
  );

  // Build job has zero secrets and no environment.
  const buildJob = stripYamlComments(jobs["preview-build"] ?? "");
  assert.ok(buildJob, "preview-build job must exist");
  assert.ok(!buildJob.includes("secrets."), "preview-build must not access any secrets");
  assert.ok(!/^\s+environment:/m.test(buildJob), "preview-build must not enter a deployment environment");
  assert.ok(buildJob.includes("pnpm check:preview"), "preview-build must run pnpm check:preview");
  assert.ok(buildJob.includes("pnpm build:preview"), "preview-build must run pnpm build:preview");

  // Deploy job runs in web-preview environment with zero PR checkout / pnpm install.
  const deployJob = stripYamlComments(jobs["preview-deploy"] ?? "");
  assert.ok(deployJob, "preview-deploy job must exist");
  assert.ok(deployJob.includes("needs: preview-build"), "preview-deploy must depend on preview-build");
  assert.ok(deployJob.includes("name: web-preview"), "preview-deploy must use web-preview environment");
  assert.ok(deployJob.includes("secrets.CLOUDFLARE_PREVIEW_API_TOKEN"), "preview-deploy must use CLOUDFLARE_PREVIEW_API_TOKEN");
  assert.ok(!deployJob.includes("actions/checkout"), "preview-deploy must never check out PR code");
  assert.ok(!deployJob.includes("pnpm install"), "preview-deploy must never run pnpm install");
  assert.ok(deployJob.includes("wrangler@4.152.0 preview"), "preview-deploy must pin wrangler@4.152.0 preview");
  assert.ok(deployJob.includes("--ignore-base-config"), "preview-deploy must pass --ignore-base-config");
  assert.ok(deployJob.includes("curl -fsS"), "preview-deploy must curl the live preview URL");
  assert.ok(deployJob.includes("content-security-policy") && deployJob.includes("x-robots-tag"), "preview-deploy must verify CSP and X-Robots-Tag");

  // Cleanup job runs in web-preview environment with zero PR checkout / pnpm install.
  const cleanupJob = stripYamlComments(jobs["preview-cleanup"] ?? "");
  assert.ok(cleanupJob, "preview-cleanup job must exist");
  assert.ok(cleanupJob.includes("environment: web-preview"), "preview-cleanup must use web-preview environment");
  assert.ok(cleanupJob.includes("secrets.CLOUDFLARE_PREVIEW_API_TOKEN"), "preview-cleanup must use CLOUDFLARE_PREVIEW_API_TOKEN");
  assert.ok(!cleanupJob.includes("actions/checkout"), "preview-cleanup must never check out PR code");
  assert.ok(!cleanupJob.includes("pnpm install"), "preview-cleanup must never run pnpm install");
  assert.ok(cleanupJob.includes("wrangler@4.152.0 preview delete"), "preview-cleanup must pin wrangler@4.152.0 preview delete");

  // Trusted inline policy in workflow stays in sync with web/wrangler.preview.jsonc and web/preview/headers.ts.
  const wranglerConfig = JSON.parse(readFileSync(WRANGLER_PATH, "utf8")) as Record<string, unknown>;
  assert.ok(deployJob.includes(`name: "${wranglerConfig.name}"`));
  assert.ok(deployJob.includes(`compatibility_date: "${wranglerConfig.compatibility_date}"`));
  for (const directive of PREVIEW_CSP.split("; ")) {
    assert.ok(deployJob.includes(`"${directive}"`), `workflow EXPECTED_CSP missing directive: ${directive}`);
  }
  assert.ok(deployJob.includes("X-Robots-Tag: noindex, nofollow"));
  assert.ok(deployJob.includes('const EXPECTED_ROBOTS = "User-agent: *\\nDisallow: /\\n";'));
});

test(".github/workflows/web-preview.yml skips all jobs when WEB_PREVIEW_DEPLOY is unset, for forks, and for Dependabot", () => {
  const workflow = readFileSync(WORKFLOW_PATH, "utf8");
  const jobs = parseWorkflowJobs(workflow);
  const buildIf = extractJobIf(jobs["preview-build"]!);
  const deployIf = extractJobIf(jobs["preview-deploy"]!);
  const cleanupIf = extractJobIf(jobs["preview-cleanup"]!);

  const repo = "getdroppen/droppen";

  const scenarios: Array<{
    name: string;
    ctx: SimulatedContext;
    expect: { build: boolean; deploy: boolean; cleanup: boolean };
  }> = [
    {
      name: "WEB_PREVIEW_DEPLOY unset skips everything",
      ctx: { action: "opened", webPreviewDeploy: undefined, repository: repo, headRepoFullName: repo, actor: "maintainer", prAuthor: "maintainer" },
      expect: { build: false, deploy: false, cleanup: false },
    },
    {
      name: "WEB_PREVIEW_DEPLOY=false skips everything",
      ctx: { action: "synchronize", webPreviewDeploy: "false", repository: repo, headRepoFullName: repo, actor: "maintainer", prAuthor: "maintainer" },
      expect: { build: false, deploy: false, cleanup: false },
    },
    {
      name: "fork PR skips everything even when enabled",
      ctx: { action: "opened", webPreviewDeploy: "true", repository: repo, headRepoFullName: "external-user/droppen", actor: "external-user", prAuthor: "external-user" },
      expect: { build: false, deploy: false, cleanup: false },
    },
    {
      name: "deleted fork PR (head.repo == null) skips everything",
      ctx: { action: "closed", webPreviewDeploy: "true", repository: repo, headRepoFullName: null, actor: "maintainer", prAuthor: "external-user" },
      expect: { build: false, deploy: false, cleanup: false },
    },
    {
      name: "Dependabot PR skips everything even on in-repo branch",
      ctx: { action: "opened", webPreviewDeploy: "true", repository: repo, headRepoFullName: repo, actor: "dependabot[bot]", prAuthor: "dependabot[bot]" },
      expect: { build: false, deploy: false, cleanup: false },
    },
    {
      name: "in-repo open PR with WEB_PREVIEW_DEPLOY=true runs build+deploy and skips cleanup",
      ctx: { action: "synchronize", webPreviewDeploy: "true", repository: repo, headRepoFullName: repo, actor: "maintainer", prAuthor: "maintainer" },
      expect: { build: true, deploy: true, cleanup: false },
    },
    {
      name: "in-repo closed PR with WEB_PREVIEW_DEPLOY=true runs cleanup and skips build+deploy",
      ctx: { action: "closed", webPreviewDeploy: "true", repository: repo, headRepoFullName: repo, actor: "maintainer", prAuthor: "maintainer" },
      expect: { build: false, deploy: false, cleanup: true },
    },
  ];

  for (const s of scenarios) {
    assert.equal(evalWorkflowIf(buildIf, s.ctx), s.expect.build, `${s.name} (preview-build)`);
    assert.equal(evalWorkflowIf(deployIf, s.ctx), s.expect.deploy, `${s.name} (preview-deploy)`);
    assert.equal(evalWorkflowIf(cleanupIf, s.ctx), s.expect.cleanup, `${s.name} (preview-cleanup)`);
  }
});
