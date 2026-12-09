// Turn the built web app into the three static hosts the harness serves.
//
// On a tree with the cloud build (`web/build/cloud-mode.ts` and its
// `DROPPEN_WEB_ROLE`), `prepare.mjs` builds the real `app` and `site` outputs
// and this script serves them as they are:
//
// - `my.droppen.test`  the app role (WebAuthn, API and socket in `connect-src`)
// - `www.droppen.test` the site role (public pages, no WebAuthn, `'self'`)
// - `droppen.test`     the same site role, with the hub's `apex_mode: move`
//                      answer, so the real move notice runs
//
// The only edits are the fixture's: a deliberate break for the mutation run,
// and `apex_mode` in `/.well-known/droppen-hub` (the build writes the hosts
// file; a hub adds `apex_mode`, and the legacy page needs it to run the move
// notice instead of the app).
//
// On a tree without the cloud build (or without roles), the fallback is a
// normal build plus a marker and a small fetch shim on `my.`, and hand-written
// site/apex pages carrying the target policies. It exists only so the harness
// can run against older trees.
import { cpSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { HOSTS } from "./certs.mjs";

const here = dirname(fileURLToPath(import.meta.url));
export const E2E_ROOT = resolve(here, "..");
export const REPO_ROOT = resolve(E2E_ROOT, "..");
export const OUT = join(E2E_ROOT, ".e2e");
export const DIST = join(OUT, "dist");
/** The two role builds, copied out of `web/dist` before the next one overwrites it. */
export const BUILDS = join(OUT, "builds");

export const ORIGINS = {
  app: `https://${HOSTS.app}`,
  site: `https://${HOSTS.site}`,
  apex: `https://${HOSTS.apex}`,
  api: `https://${HOSTS.api}`,
  hub: `wss://${HOSTS.api}`,
};

/** Deterministic marker both cloud builds write (`DROPPEN_WEB_HUB_ORIGIN`). */
export const APP_MARKER = ORIGINS.hub;

/** The hub's answer a real hub serves (`apex_mode`): the site build's file has no field for it. */
const HUB_DOC_WITH_APEX = `${JSON.stringify({ origin: ORIGINS.hub, app: ORIGINS.app, site: ORIGINS.site, apex_mode: "move" }, null, 2)}\n`;

function replaceOrThrow(file, from, to) {
  const text = readFileSync(file, "utf8");
  if (!text.includes(from)) throw new Error(`${file} has no ${JSON.stringify(from)} to rewrite`);
  writeFileSync(file, text.replaceAll(from, to));
}

/** Point every static host's hosts document at the hub's full answer. */
function writeHostsDocument(dir) {
  const wellKnown = join(dir, ".well-known");
  mkdirSync(wellKnown, { recursive: true });
  writeFileSync(join(wellKnown, "droppen-hub"), HUB_DOC_WITH_APEX);
}

function* jsFiles(dir) {
  if (!existsSync(dir)) return;
  for (const name of readdirSync(dir)) {
    const file = join(dir, name);
    if (statSync(file).isDirectory()) yield* jsFiles(file);
    else if (name.endsWith(".js")) yield file;
  }
}

// ------------------------------------------------------- real cloud builds

/** `builds/app` → `dist/app`, with only the mutation of the acceptance run. */
function appFromCloud(dest, mutation) {
  cpSync(join(BUILDS, "app"), dest, { recursive: true });
  const index = join(dest, "index.html");
  const html = readFileSync(index, "utf8");
  if (!/<meta\b[^>]*\bname\s*=\s*["'](?:droppen-hub|rh-hub)["']/i.test(html)) {
    throw new Error(`${index} carries no droppen-hub marker: is DROPPEN_WEB_MODE=cloud set for the app build?`);
  }
  if (mutation === "marker") {
    writeFileSync(index, html.replace(/(<meta\b[^>]*\bname\s*=\s*["'](?:droppen-hub|rh-hub)["'][^>]*\bcontent\s*=\s*["'])[^"']*(["'])/i, "$1wss://api.droppen.invalid$2"));
  } else if (mutation === "api-base") {
    // The marker is the API base's one source (`hubHttpOrigin()`); break the
    // ws→http rewrite in the bundle, so the marker stays right and the calls
    // go nowhere. (The string survives minification; see the self-check.)
    let broken = false;
    for (const file of jsFiles(join(dest, "assets"))) {
      const text = readFileSync(file, "utf8");
      if (!text.includes("http$1://")) continue;
      writeFileSync(file, text.replaceAll("http$1://", "http$1://e2e-broken."));
      broken = true;
    }
    if (!broken) throw new Error("api-base mutation: the built app has no ws→http rewrite to break");
  }
  writeHostsDocument(dest);
}

/** `builds/site` → `dist/site` and `dist/apex`; the site policy is the only mutation. */
function siteFromCloud(dest, mutation) {
  cpSync(join(BUILDS, "site"), dest, { recursive: true });
  if (mutation === "site-policy") {
    const headers = join(dest, "_headers");
    replaceOrThrow(headers, "publickey-credentials-get=()", "publickey-credentials-get=(self)");
    replaceOrThrow(headers, "publickey-credentials-create=()", "publickey-credentials-create=(self)");
  }
  writeHostsDocument(dest);
}

/**
 * Write `app`, `site` and `apex` under `.e2e/dist` from the real role builds
 * in `.e2e/builds` (see `prepare.mjs`). `E2E_MUTATION` names a deliberate
 * break the acceptance run catches: `marker`, `cors`, `site-policy` or
 * `api-base`.
 */
export function buildFixtures({ mutation = process.env.E2E_MUTATION ?? "" } = {}) {
  rmSync(DIST, { recursive: true, force: true });
  for (const name of ["app", "site", "apex"]) mkdirSync(join(DIST, name), { recursive: true });
  appFromCloud(join(DIST, "app"), mutation);
  siteFromCloud(join(DIST, "site"), mutation);
  siteFromCloud(join(DIST, "apex"), mutation);
  writeFileSync(join(OUT, "mutation.json"), `${JSON.stringify({ mutation }, null, 2)}\n`);
  return DIST;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  console.log(buildFixtures());
}
