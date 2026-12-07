// Verifies the isolated PR preview deployment setup:
// 1. web/wrangler.preview.jsonc strict allowlist (no routes/bindings/vars/secrets)
// 2. validatePreviewDist strict allowlist, byte-exact _headers/robots.txt, and
//    best-effort HTML attribute scan (CSP is the enforced boundary)
// 3. Inline deploy-gate script extracted from web-preview-deploy.yml executed
//    directly against every positive and negative M2 artifact case
// 4. Three-workflow H1 security separation (untrusted pull_request build with
//    zero secrets/environment; trusted main-branch workflow_run deploy with zero
//    PR checkout, locked npm ci --ignore-scripts, variable-driven account/worker,
//    and L2 rollback; trusted main-branch pull_request_target/schedule cleanup
//    with no paths filter, retries, and strict 10025 absent handling)
// 5. Locked .github/preview-wrangler/package-lock.json integrity
// 6. Skip-matrix evaluation across all jobs when WEB_PREVIEW_DEPLOY is unset,
//    for forks, deleted forks, non-default base branches, and Dependabot.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
// @ts-expect-error — plain .mjs script without .d.ts
import {
  EXPECTED_PREVIEW_HEADERS,
  EXPECTED_PREVIEW_ROBOTS,
  parseHtmlAttributes,
  validatePreviewDist,
  validatePreviewWranglerConfig,
} from "../../scripts/check-preview-boundary.mjs";
import { PREVIEW_CSP, PREVIEW_HEADERS_FILE, PREVIEW_ROBOTS_TXT } from "../preview/headers";

const REPO_ROOT = resolve(import.meta.dirname, "../..");
const BUILD_WORKFLOW_PATH = join(REPO_ROOT, ".github/workflows/web-preview.yml");
const DEPLOY_WORKFLOW_PATH = join(REPO_ROOT, ".github/workflows/web-preview-deploy.yml");
const CLEANUP_WORKFLOW_PATH = join(REPO_ROOT, ".github/workflows/web-preview-cleanup.yml");
const WRANGLER_PATH = join(REPO_ROOT, "web/wrangler.preview.jsonc");
const LOCK_PKG_PATH = join(REPO_ROOT, ".github/preview-wrangler/package.json");
const LOCK_FILE_PATH = join(REPO_ROOT, ".github/preview-wrangler/package-lock.json");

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
  '    <link rel="icon" href="/favicon.svg" type="image/svg+xml" />',
  "    <title>Droppen Preview</title>",
  "  </head>",
  "  <body>",
  '    <div id="root"></div>',
  '    <script type="module" src="/assets/index-abc123.js"></script>',
  "  </body>",
  "</html>",
].join("\n");

const VALID_DIST_FILES: Record<string, string> = {
  "index.html": VALID_INDEX_HTML,
  _headers: PREVIEW_HEADERS_FILE,
  "robots.txt": PREVIEW_ROBOTS_TXT,
  "favicon.svg": '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
  "assets/index-abc123.js": "console.log('preview');\n",
  "assets/style-abc123.css": "body{margin:0}\n",
  "assets/font-abc123.woff2": "wOF2",
};

function stripYamlComments(text: string): string {
  return text
    .split("\n")
    .filter((line) => !/^\s*#/.test(line))
    .join("\n");
}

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

function extractJobIf(jobBlock: string): string {
  const match = /^\s{4}if:\s*>-\n((?:\s{6}.+\n)+)/m.exec(jobBlock);
  assert.ok(match, "expected folded job-level if: >- condition");
  return match[1]!
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .join(" ");
}

/** Extract the inline Node allowlist gate script from web-preview-deploy.yml. */
function extractDeployGateScript(deployWorkflow: string): string {
  const marker = "Write trusted Wrangler config and verify config and artifact allowlist";
  const stepStart = deployWorkflow.indexOf(marker);
  assert.ok(stepStart >= 0, "could not locate deploy allowlist gate step");
  const nodeStart = deployWorkflow.indexOf("node <<'NODE'\n", stepStart);
  assert.ok(nodeStart >= 0, "could not locate node heredoc in deploy allowlist gate step");
  const bodyStart = nodeStart + "node <<'NODE'\n".length;
  const bodyEnd = deployWorkflow.indexOf("\n          NODE", bodyStart);
  assert.ok(bodyEnd > bodyStart, "could not locate closing NODE marker in deploy allowlist gate step");
  return deployWorkflow
    .slice(bodyStart, bodyEnd)
    .split("\n")
    .map((line) => (line.startsWith("          ") ? line.slice(10) : line))
    .join("\n");
}

interface SimulatedContext {
  eventName: string;
  action: string;
  ref: string;
  defaultBranch: string;
  webPreviewDeploy: string | undefined;
  repository: string;
  baseRef: string;
  headRepoFullName: string | null;
  actor: string;
  prAuthor: string;
  workflowRunEvent: string;
  workflowRunConclusion: string;
}

/** Evaluate a workflow boolean expression made of `&&`, `||`, `(...)`, `==`, `!=`, and `format(...)`. */
function evalWorkflowExpr(expr: string, ctx: SimulatedContext): boolean {
  const resolveToken = (raw: string): string | null => {
    const token = raw.trim();
    if (token === "null") return null;
    if (token.startsWith("'") && token.endsWith("'")) return token.slice(1, -1);
    const fmt = /^format\('([^']+)',\s*(.+)\)$/.exec(token);
    if (fmt) {
      const arg = resolveToken(fmt[2]!) ?? "";
      return fmt[1]!.replace("{0}", arg);
    }
    switch (token) {
      case "github.event_name":
        return ctx.eventName;
      case "github.event.action":
        return ctx.action;
      case "github.ref":
        return ctx.ref;
      case "github.event.repository.default_branch":
        return ctx.defaultBranch;
      case "vars.WEB_PREVIEW_DEPLOY":
        return ctx.webPreviewDeploy ?? "";
      case "github.repository":
        return ctx.repository;
      case "github.event.pull_request.base.ref":
        return ctx.baseRef;
      case "github.event.pull_request.head.repo":
      case "github.event.workflow_run.head_repository":
        return ctx.headRepoFullName === null ? null : "[repo]";
      case "github.event.pull_request.head.repo.full_name":
      case "github.event.workflow_run.head_repository.full_name":
        return ctx.headRepoFullName ?? "";
      case "github.actor":
      case "github.event.workflow_run.actor.login":
        return ctx.actor;
      case "github.event.pull_request.user.login":
        return ctx.prAuthor;
      case "github.event.workflow_run.event":
        return ctx.workflowRunEvent;
      case "github.event.workflow_run.conclusion":
        return ctx.workflowRunConclusion;
      default:
        throw new Error(`Unhandled expression token in test evaluator: ${token}`);
    }
  };

  const splitTopLevel = (input: string, op: "&&" | "||"): string[] => {
    const parts: string[] = [];
    let depth = 0;
    let inQuote = false;
    let start = 0;
    for (let i = 0; i < input.length; i += 1) {
      const ch = input[i]!;
      if (ch === "'") inQuote = !inQuote;
      else if (!inQuote && ch === "(") depth += 1;
      else if (!inQuote && ch === ")") depth -= 1;
      else if (!inQuote && depth === 0 && input.slice(i, i + 2) === op) {
        parts.push(input.slice(start, i).trim());
        start = i + 2;
        i += 1;
      }
    }
    parts.push(input.slice(start).trim());
    return parts;
  };

  const evalNode = (node: string): boolean => {
    const trimmed = node.trim();
    const orParts = splitTopLevel(trimmed, "||");
    if (orParts.length > 1) return orParts.some(evalNode);
    const andParts = splitTopLevel(trimmed, "&&");
    if (andParts.length > 1) return andParts.every(evalNode);
    if (trimmed.startsWith("(") && trimmed.endsWith(")")) {
      return evalNode(trimmed.slice(1, -1));
    }
    const cmp = /^(.+?)\s*(==|!=)\s*(.+)$/.exec(trimmed);
    assert.ok(cmp, `Expected comparison clause, got: ${trimmed}`);
    const lhs = resolveToken(cmp[1]!);
    const rhs = resolveToken(cmp[3]!);
    return cmp[2] === "==" ? lhs === rhs : lhs !== rhs;
  };

  return evalNode(expr);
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

test("parseHtmlAttributes distinguishes data-src from src accurately", () => {
  const spoofed: Map<string, string> = parseHtmlAttributes(' type="module" data-src="/assets/a.js" ');
  assert.equal(spoofed.has("src"), false);
  assert.equal(spoofed.get("data-src"), "/assets/a.js");

  const real: Map<string, string> = parseHtmlAttributes('type="module" SRC="/assets/app.js" crossorigin');
  assert.equal(real.get("src"), "/assets/app.js");
  assert.equal(real.has("crossorigin"), true);
});

test("validatePreviewDist accepts a hardened allowlisted preview bundle", () => {
  const dir = makeDistTree(VALID_DIST_FILES);
  try {
    const problems: string[] = validatePreviewDist(dir);
    assert.deepEqual(problems, []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

const NEGATIVE_DIST_CASES: Array<[string, Record<string, string>, string]> = [
  ["_redirects at root", { ...VALID_DIST_FILES, _redirects: "/* https://evil.example.test/:splat 302\n" }, "_redirects"],
  ["_routes.json at root", { ...VALID_DIST_FILES, "_routes.json": '{"version":1,"include":["/*"]}' }, "_routes.json"],
  ["_worker.js at root", { ...VALID_DIST_FILES, "_worker.js": "export default { fetch() {} };" }, "_worker.js"],
  [".assetsignore at root", { ...VALID_DIST_FILES, ".assetsignore": "_headers\n" }, ".assetsignore"],
  ["arbitrary dotfile at root", { ...VALID_DIST_FILES, ".env": "SECRET=1\n" }, "dotfile"],
  ["dotfile inside assets/", { ...VALID_DIST_FILES, "assets/.hidden.js": "1" }, "dotfile"],
  ["underscore control file inside assets/", { ...VALID_DIST_FILES, "assets/_custom.js": "1" }, "underscore"],
  ["service worker", { ...VALID_DIST_FILES, "sw.js": "" }, "sw.js"],
  ["manifest.webmanifest", { ...VALID_DIST_FILES, "manifest.webmanifest": "{}" }, "manifest.webmanifest"],
  ["landing tour directory", { ...VALID_DIST_FILES, "tour/slide-1.webp": "webp" }, "tour"],
  ["splash directory", { ...VALID_DIST_FILES, "splash/ios.png": "png" }, "splash"],
  ["og.png at root", { ...VALID_DIST_FILES, "og.png": "png" }, "og.png"],
  [".well-known directory", { ...VALID_DIST_FILES, ".well-known/security.txt": "x" }, ".well-known"],
  ["disallowed top-level file", { ...VALID_DIST_FILES, "extra.txt": "nope" }, "disallowed top-level file"],
  ["disallowed top-level directory", { ...VALID_DIST_FILES, "extra/app.js": "1" }, "disallowed top-level directory"],
  ["disallowed asset extension (.html)", { ...VALID_DIST_FILES, "assets/evil.html": "<h1>x</h1>" }, "disallowed asset"],
  ["disallowed asset extension (.json)", { ...VALID_DIST_FILES, "assets/config.json": "{}" }, "disallowed asset"],
  [
    "script data-src spoof bypass",
    { ...VALID_DIST_FILES, "index.html": VALID_INDEX_HTML.replace("</body>", '<script data-src="/assets/a.js">alert(1)</script></body>') },
    "without a src",
  ],
  [
    "inline script without src",
    { ...VALID_DIST_FILES, "index.html": VALID_INDEX_HTML.replace("</body>", "<script>window.__x = 1;</script></body>") },
    "without a src",
  ],
  [
    "script with external https src",
    { ...VALID_DIST_FILES, "index.html": VALID_INDEX_HTML.replace("</body>", '<script src="https://evil.example.test/x.js"></script></body>') },
    "local assets/ path",
  ],
  [
    "script with src plus inline body",
    { ...VALID_DIST_FILES, "index.html": VALID_INDEX_HTML.replace("</body>", '<script src="/assets/index-abc123.js">evil()</script></body>') },
    "inline body",
  ],
  [
    "meta http-equiv refresh",
    { ...VALID_DIST_FILES, "index.html": VALID_INDEX_HTML.replace("<head>", '<head><meta http-equiv="refresh" content="0;url=https://evil.example.test" />') },
    "refresh",
  ],
  [
    "droppen-hub meta",
    { ...VALID_DIST_FILES, "index.html": VALID_INDEX_HTML.replace("<head>", '<head><meta name="droppen-hub" content="wss://hub.example.test" />') },
    "hub meta",
  ],
  [
    "base tag in index.html",
    { ...VALID_DIST_FILES, "index.html": VALID_INDEX_HTML.replace("<head>", '<head><base href="https://evil.example.test/" />') },
    "<base>",
  ],
  [
    "weakened connect-src CSP",
    { ...VALID_DIST_FILES, _headers: PREVIEW_HEADERS_FILE.replace("connect-src 'self'", "connect-src 'self' https://api.droppen.app") },
    "_headers",
  ],
  [
    "missing X-Robots-Tag",
    { ...VALID_DIST_FILES, _headers: PREVIEW_HEADERS_FILE.replace("  X-Robots-Tag: noindex, nofollow\n", "") },
    "_headers",
  ],
  [
    "trailing rule appended to _headers",
    { ...VALID_DIST_FILES, _headers: `${PREVIEW_HEADERS_FILE}\n/extra\n  X-Extra: 1\n` },
    "_headers",
  ],
  [
    "permissive robots.txt",
    { ...VALID_DIST_FILES, "robots.txt": "User-agent: *\nDisallow: /dl/\n" },
    "robots.txt",
  ],
];

test("local check:preview:dist policy constants match web/preview/headers.ts byte-for-byte", () => {
  assert.equal(EXPECTED_PREVIEW_HEADERS, PREVIEW_HEADERS_FILE);
  assert.equal(EXPECTED_PREVIEW_ROBOTS, PREVIEW_ROBOTS_TXT);
});

test("validatePreviewDist rejects every M2 forbidden file, dotfile, unknown extension, data-src script, refresh meta, and policy drift", () => {
  for (const [label, files, expectedSubstring] of NEGATIVE_DIST_CASES) {
    const dir = makeDistTree(files);
    try {
      const problems: string[] = validatePreviewDist(dir);
      assert.ok(
        problems.some((p) => p.toLowerCase().includes(expectedSubstring.toLowerCase())),
        `${label}: expected problem containing "${expectedSubstring}", got: ${problems.join("; ")}`,
      );
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  const symlinkDir = makeDistTree(VALID_DIST_FILES);
  try {
    symlinkSync("/etc/hosts", join(symlinkDir, "assets/leak.js"));
    const problems: string[] = validatePreviewDist(symlinkDir);
    assert.ok(problems.some((p) => p.includes("symlink")));
  } finally {
    rmSync(symlinkDir, { recursive: true, force: true });
  }
});

test("inline deploy gate script in web-preview-deploy.yml passes valid dist and blocks every M2 negative case", () => {
  const deployWorkflow = readFileSync(DEPLOY_WORKFLOW_PATH, "utf8");
  const gateScript = extractDeployGateScript(deployWorkflow);

  const runGate = (files: Record<string, string>, workerName = "droppen-preview") => {
    const workDir = mkdtempSync(join(tmpdir(), "droppen-gate-test-"));
    const distDir = join(workDir, "dist-preview");
    for (const [rel, content] of Object.entries(files)) {
      mkdirSync(dirname(join(distDir, rel)), { recursive: true });
      writeFileSync(join(distDir, rel), content);
    }
    try {
      return spawnSync(process.execPath, ["-e", gateScript], {
        env: { ...process.env, PREVIEW_WORK_DIR: workDir, WORKER_NAME: workerName },
        encoding: "utf8",
      });
    } finally {
      rmSync(workDir, { recursive: true, force: true });
    }
  };

  const ok = runGate(VALID_DIST_FILES, "droppen-preview");
  assert.equal(ok.status, 0, `expected valid dist to pass deploy gate, stderr: ${ok.stderr}`);

  const altWorker = runGate(VALID_DIST_FILES, "droppen-web-preview");
  assert.equal(altWorker.status, 0, `expected custom preview worker name to pass, stderr: ${altWorker.stderr}`);

  for (const prodWorker of ["droppen-my", "droppen-www", "custom-worker"]) {
    const blocked = runGate(VALID_DIST_FILES, prodWorker);
    assert.notEqual(blocked.status, 0, `expected deploy gate to reject worker name "${prodWorker}"`);
  }

  for (const [label, files] of NEGATIVE_DIST_CASES) {
    const res = runGate(files);
    assert.notEqual(res.status, 0, `expected inline deploy gate to reject: ${label}`);
  }
});

test("locked .github/preview-wrangler lockfile pins only wrangler@4.171.0 with integrity hashes and zero scripts", () => {
  const pkg = JSON.parse(readFileSync(LOCK_PKG_PATH, "utf8")) as {
    dependencies?: Record<string, string>;
    devDependencies?: Record<string, string>;
    scripts?: Record<string, string>;
  };
  assert.deepEqual(pkg.dependencies, { wrangler: "4.171.0" });
  assert.equal(pkg.devDependencies, undefined);
  assert.equal(pkg.scripts, undefined);

  const lock = JSON.parse(readFileSync(LOCK_FILE_PATH, "utf8")) as {
    lockfileVersion?: number;
    packages?: Record<string, { version?: string; integrity?: string }>;
  };
  assert.equal(lock.lockfileVersion, 3);
  assert.equal(lock.packages?.["node_modules/wrangler"]?.version, "4.171.0");
  const entries = Object.entries(lock.packages ?? {}).filter(([k]) => k !== "");
  assert.ok(entries.length > 10, "expected resolved transitive packages in lockfile");
  for (const [pkgPath, entry] of entries) {
    assert.ok(
      typeof entry.integrity === "string" && entry.integrity.startsWith("sha512-"),
      `missing sha512 integrity hash for ${pkgPath}`,
    );
  }
});

test("H1 three-workflow separation enforces zero secrets in PR build, default-branch workflow_run deploy, L1/L2/L3 hardening", () => {
  const buildRaw = readFileSync(BUILD_WORKFLOW_PATH, "utf8");
  const deployRaw = readFileSync(DEPLOY_WORKFLOW_PATH, "utf8");
  const cleanupRaw = readFileSync(CLEANUP_WORKFLOW_PATH, "utf8");

  const buildCode = stripYamlComments(buildRaw);
  const deployCode = stripYamlComments(deployRaw);
  const cleanupCode = stripYamlComments(cleanupRaw);

  // 1. Untrusted PR build workflow (web-preview.yml): pull_request only, ZERO secrets, ZERO environment.
  assert.ok(/^\s*pull_request:\s*$/m.test(buildCode), "web-preview.yml must trigger on pull_request");
  assert.ok(!buildCode.includes("pull_request_target"), "web-preview.yml must never use pull_request_target");
  assert.ok(!buildCode.includes("workflow_run"), "web-preview.yml must never use workflow_run");
  assert.ok(!buildCode.includes("secrets."), "web-preview.yml must never reference any secrets");
  assert.ok(!/^\s+environment:/m.test(buildCode), "web-preview.yml must never enter a deployment environment");
  assert.ok(/^permissions:\s*\{\}\s*$/m.test(buildCode), "web-preview.yml top-level permissions must be {}");
  assert.ok(buildCode.includes("persist-credentials: false"), "web-preview.yml checkout must disable persist-credentials");
  assert.ok(buildCode.includes("pnpm check:preview"), "web-preview.yml must run pnpm check:preview");
  assert.ok(buildCode.includes("pnpm build:preview"), "web-preview.yml must run pnpm build:preview");
  assert.ok(buildCode.includes("pnpm check:preview:dist"), "web-preview.yml must run pnpm check:preview:dist");

  // 2. Trusted deploy workflow (web-preview-deploy.yml): default-branch workflow_run, ZERO PR checkout.
  assert.ok(/^\s*workflow_run:\s*$/m.test(deployCode), "web-preview-deploy.yml must trigger on workflow_run");
  assert.ok(!deployCode.includes("pull_request_target"), "web-preview-deploy.yml must not use pull_request_target");
  assert.ok(!deployCode.includes("actions/checkout"), "web-preview-deploy.yml must never check out PR code");
  assert.ok(!deployCode.includes("pnpm install"), "web-preview-deploy.yml must never run pnpm install");
  assert.ok(!deployCode.includes("secrets.CLOUDFLARE_API_TOKEN"), "production CLOUDFLARE_API_TOKEN must never appear");
  assert.ok(/^permissions:\s*\{\}\s*$/m.test(deployCode), "web-preview-deploy.yml top-level permissions must be {}");
  assert.ok(deployCode.includes("name: web-preview"), "web-preview-deploy.yml must use web-preview environment");
  assert.ok(deployCode.includes("secrets.CLOUDFLARE_PREVIEW_API_TOKEN"), "must use CLOUDFLARE_PREVIEW_API_TOKEN");
  assert.ok(deployCode.includes("vars.CLOUDFLARE_ACCOUNT_ID"), "must support CLOUDFLARE_ACCOUNT_ID variable");
  assert.ok(deployCode.includes("vars.WEB_PREVIEW_WORKER_NAME"), "must support WEB_PREVIEW_WORKER_NAME variable");
  assert.ok(deployCode.includes("run-id: ${{ github.event.workflow_run.id }}"), "must download artifact by workflow_run.id");
  assert.ok(deployCode.includes("ci --ignore-scripts"), "L1: must install locked Wrangler with npm ci --ignore-scripts");
  assert.ok(deployCode.includes('WRANGLER_SEND_METRICS: "false"'), "L1: must disable Wrangler telemetry");
  assert.ok(deployCode.includes("--ignore-base-config"), "must pass --ignore-base-config");
  assert.ok(deployCode.includes("curl -fsS"), "must curl live preview URL");
  assert.ok(
    deployCode.includes("if: failure() && steps.publish.outcome != 'skipped' && steps.verify.outcome != 'success'"),
    "L2: must roll back preview when publish partially fails or live verification fails",
  );
  assert.ok(deployCode.includes("preview delete"), "L2: rollback step must run wrangler preview delete");

  // Verify rollback step condition matrix directly across step outcomes.
  const shouldRollback = (
    jobFailed: boolean,
    publishOutcome: "success" | "failure" | "skipped",
    verifyOutcome: "success" | "failure" | "skipped",
  ) => jobFailed && publishOutcome !== "skipped" && verifyOutcome !== "success";
  assert.equal(shouldRollback(true, "success", "failure"), true, "rolls back when verify fails after publish");
  assert.equal(shouldRollback(true, "failure", "skipped"), true, "rolls back when publish itself fails partway through");
  assert.equal(shouldRollback(true, "skipped", "skipped"), false, "skips rollback when publish never ran (e.g. gate failed)");
  assert.equal(shouldRollback(false, "success", "success"), false, "skips rollback on clean deploy");

  // Trusted inline policy in web-preview-deploy.yml stays in sync with headers.ts and wrangler.preview.jsonc.
  const wranglerConfig = JSON.parse(readFileSync(WRANGLER_PATH, "utf8")) as Record<string, unknown>;
  assert.ok(deployCode.includes(`compatibility_date: "${wranglerConfig.compatibility_date}"`));
  for (const directive of PREVIEW_CSP.split("; ")) {
    assert.ok(deployCode.includes(`"${directive}"`), `deploy workflow EXPECTED_CSP missing directive: ${directive}`);
  }
  assert.ok(deployCode.includes("X-Robots-Tag: noindex, nofollow"));
  assert.ok(deployCode.includes('const EXPECTED_ROBOTS = "User-agent: *\\nDisallow: /\\n";'));

  // 3. Trusted cleanup + sweep workflow (web-preview-cleanup.yml): NO paths filter, ZERO PR checkout, retries + strict 10025.
  assert.ok(/^\s*pull_request_target:\s*$/m.test(cleanupCode), "web-preview-cleanup.yml must handle pull_request_target closed");
  assert.ok(/^\s*schedule:\s*$/m.test(cleanupCode), "web-preview-cleanup.yml must include scheduled sweep");
  assert.ok(/^\s*workflow_dispatch:\s*$/m.test(cleanupCode), "web-preview-cleanup.yml must support manual sweep");
  assert.ok(!/^\s*paths:/m.test(cleanupCode), "L3: cleanup workflow must NOT use paths: filter");
  assert.ok(!cleanupCode.includes("actions/checkout"), "web-preview-cleanup.yml must never check out PR code");
  assert.ok(!cleanupCode.includes("pnpm install"), "web-preview-cleanup.yml must never run pnpm install");
  assert.ok(!cleanupCode.includes("secrets.CLOUDFLARE_API_TOKEN"), "production CLOUDFLARE_API_TOKEN must never appear");
  assert.ok(/^permissions:\s*\{\}\s*$/m.test(cleanupCode), "web-preview-cleanup.yml top-level permissions must be {}");
  assert.ok(cleanupCode.includes("ci --ignore-scripts"), "L1: cleanup must install locked Wrangler with --ignore-scripts");
  assert.ok(cleanupCode.includes('WRANGLER_SEND_METRICS: "false"'), "L1: cleanup must disable Wrangler telemetry");
  assert.ok(cleanupCode.includes("10025"), "L3: cleanup must match exact Cloudflare 10025 PREVIEW_NOT_FOUND code");
  assert.ok(!cleanupCode.includes("10007"), "L3: cleanup must NOT treat 10007 WORKER_NOT_FOUND as already deleted");
  assert.ok(cleanupCode.includes("-f state=inactive"), "L3: cleanup must mark GitHub deployments inactive");
});

test("all three preview workflows skip cleanly when WEB_PREVIEW_DEPLOY is unset, for forks, non-default bases, and Dependabot", () => {
  const buildIf = extractJobIf(parseWorkflowJobs(readFileSync(BUILD_WORKFLOW_PATH, "utf8"))["preview-build"]!);
  const deployIf = extractJobIf(parseWorkflowJobs(readFileSync(DEPLOY_WORKFLOW_PATH, "utf8"))["preview-deploy"]!);
  const cleanupJobs = parseWorkflowJobs(readFileSync(CLEANUP_WORKFLOW_PATH, "utf8"));
  const cleanupIf = extractJobIf(cleanupJobs["preview-cleanup"]!);
  const sweepIf = extractJobIf(cleanupJobs["preview-sweep"]!);

  const repo = "getdroppen/droppen";
  const baseCtx: SimulatedContext = {
    eventName: "pull_request",
    action: "synchronize",
    ref: "refs/heads/main",
    defaultBranch: "main",
    webPreviewDeploy: "true",
    repository: repo,
    baseRef: "main",
    headRepoFullName: repo,
    actor: "maintainer",
    prAuthor: "maintainer",
    workflowRunEvent: "pull_request",
    workflowRunConclusion: "success",
  };

  // Build & deploy skip matrix
  assert.equal(evalWorkflowExpr(buildIf, { ...baseCtx, webPreviewDeploy: undefined }), false, "build skips when toggle unset");
  assert.equal(evalWorkflowExpr(deployIf, { ...baseCtx, webPreviewDeploy: undefined }), false, "deploy skips when toggle unset");
  assert.equal(evalWorkflowExpr(buildIf, { ...baseCtx, webPreviewDeploy: "false" }), false, "build skips when toggle false");
  assert.equal(evalWorkflowExpr(deployIf, { ...baseCtx, webPreviewDeploy: "false" }), false, "deploy skips when toggle false");
  assert.equal(evalWorkflowExpr(buildIf, { ...baseCtx, headRepoFullName: "fork/droppen" }), false, "build skips fork PR");
  assert.equal(evalWorkflowExpr(deployIf, { ...baseCtx, headRepoFullName: "fork/droppen" }), false, "deploy skips fork PR");
  assert.equal(evalWorkflowExpr(buildIf, { ...baseCtx, headRepoFullName: null }), false, "build skips deleted fork PR");
  assert.equal(evalWorkflowExpr(deployIf, { ...baseCtx, headRepoFullName: null }), false, "deploy skips deleted fork PR");
  assert.equal(evalWorkflowExpr(buildIf, { ...baseCtx, actor: "dependabot[bot]" }), false, "build skips Dependabot");
  assert.equal(evalWorkflowExpr(deployIf, { ...baseCtx, actor: "dependabot[bot]" }), false, "deploy skips Dependabot");
  assert.equal(evalWorkflowExpr(deployIf, { ...baseCtx, workflowRunConclusion: "failure" }), false, "deploy skips failed build");
  assert.equal(evalWorkflowExpr(buildIf, baseCtx), true, "build runs for in-repo PR when enabled");
  assert.equal(evalWorkflowExpr(deployIf, baseCtx), true, "deploy runs for successful in-repo workflow_run when enabled");

  // Cleanup & sweep skip matrix
  const closeCtx: SimulatedContext = { ...baseCtx, eventName: "pull_request_target", action: "closed" };
  assert.equal(evalWorkflowExpr(cleanupIf, { ...closeCtx, webPreviewDeploy: undefined }), false, "cleanup skips when toggle unset");
  assert.equal(evalWorkflowExpr(cleanupIf, { ...closeCtx, headRepoFullName: "fork/droppen" }), false, "cleanup skips fork PR");
  assert.equal(evalWorkflowExpr(cleanupIf, { ...closeCtx, baseRef: "feat/stacked" }), false, "cleanup skips non-default base (handled by sweep)");
  assert.equal(evalWorkflowExpr(cleanupIf, { ...closeCtx, prAuthor: "dependabot[bot]" }), false, "cleanup skips Dependabot");
  assert.equal(evalWorkflowExpr(cleanupIf, closeCtx), true, "cleanup runs for closed in-repo PR targeting main");

  const schedCtx: SimulatedContext = { ...baseCtx, eventName: "schedule" };
  assert.equal(evalWorkflowExpr(sweepIf, { ...schedCtx, webPreviewDeploy: undefined }), false, "scheduled sweep skips when toggle unset");
  assert.equal(evalWorkflowExpr(sweepIf, schedCtx), true, "scheduled sweep runs on main when enabled");

  const manualCtx: SimulatedContext = { ...baseCtx, eventName: "workflow_dispatch", webPreviewDeploy: "false" };
  assert.equal(evalWorkflowExpr(sweepIf, manualCtx), true, "manual sweep runs on main even after toggle disabled");
  assert.equal(evalWorkflowExpr(sweepIf, { ...manualCtx, ref: "refs/heads/feat/evil" }), false, "manual sweep refuses non-default branch");
});
