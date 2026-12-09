// Build what the harness serves: the real web role outputs when the tree has
// them (`DROPPEN_WEB_MODE=cloud` + `DROPPEN_WEB_ROLE`), the three host
// fixtures, and a throwaway TLS certificate. Idempotent; the Playwright
// `webServer` runs it through `scripts/serve.mjs`.
import { spawnSync } from "node:child_process";
import { cpSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { BUILDS, buildFixtures, DIST, ORIGINS, OUT, REPO_ROOT } from "./build-fixtures.mjs";
import { ensureCertificates } from "./certs.mjs";

function run(command, args, env = process.env) {
  const result = spawnSync(command, args, { cwd: REPO_ROOT, env, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command} ${args.join(" ")} exited ${result.status}`);
}

function pnpm(args, env = process.env) {
  const local = spawnSync("pnpm", ["--version"], { cwd: REPO_ROOT, env, stdio: "ignore" });
  if (local.status === 0) return run("pnpm", args, env);
  return run("npx", ["-y", "pnpm@10.6.3", ...args], env);
}

function buildWeb(role) {
  console.log(`e2e: building the web app (cloud mode, role ${role})`);
  const env = {
    ...process.env,
    DROPPEN_WEB_MODE: "cloud",
    DROPPEN_WEB_HUB_ORIGIN: ORIGINS.hub,
    DROPPEN_WEB_APP_ORIGIN: ORIGINS.app,
    DROPPEN_WEB_SITE_ORIGIN: ORIGINS.site,
    DROPPEN_WEB_ROLE: role,
  };
  pnpm(["--filter", "@droppen/web", "build"], env);
}

function copyRoleBuild(name) {
  const dest = join(BUILDS, name);
  rmSync(dest, { recursive: true, force: true });
  cpSync(join(REPO_ROOT, "web", "dist"), dest, { recursive: true });
}

function roleBuildsPresent() {
  return existsSync(join(BUILDS, "app", "index.html")) && existsSync(join(BUILDS, "site", "index.html"));
}

export function prepare() {
  ensureCertificates(join(OUT, "certs"));
  if (process.env.E2E_SKIP_BUILD === "1" && roleBuildsPresent()) {
    console.log("e2e: reusing the app and site builds in .e2e/builds (E2E_SKIP_BUILD=1)");
  } else {
    buildWeb("app");
    copyRoleBuild("app");
    buildWeb("site");
    copyRoleBuild("site");
  }
  buildFixtures();
  console.log(`e2e: fixtures in ${DIST}`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  prepare();
}
