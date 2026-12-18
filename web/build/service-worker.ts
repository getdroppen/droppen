import { createHash } from "node:crypto";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/**
 * Fill in what `public/sw.js` needs to know of the build it ships with
 * (vite.config.ts `precacheBootSet`, after the files are written):
 *
 * - `PRECACHE`: the assets the app boots from, fetched by the worker's install;
 * - `PRECACHE_CLOUD`: the cloud app's chunks, which a page a hub serves boots
 *   from too (`build/local-boot.ts`), fetched by the install where a hub
 *   serves the shell;
 * - `INTEGRITY`: every file under `assets/` → the sha256 (hex) of its bytes on
 *   disk, sorted by path;
 * - `SHELL_SHA256`: the sha256 of `index.html` as built, before a hub writes
 *   its `droppen-hub` marker into it;
 * - `SHELL_SCRIPTS`: the CSP sources (`'sha256-…'`) of the shell's inline
 *   scripts, found as a hub finds them, for the policy the worker serves the
 *   offline shell with;
 * - `HUB_ORIGIN`: in a cloud build (`DROPPEN_WEB_MODE=cloud`) whose shell's
 *   marker names a hub other than droppen.app's canonical one
 *   ({@link CANONICAL_HUB}, which the worker's source names itself and every
 *   build accepts besides this origin's own), that hub, which the worker then
 *   accepts too. Empty otherwise — droppen.app's own cloud builds included —
 *   so their worker is the attested build's, byte for byte;
 * - `LANGUAGES`: each language's translations but English's (`src/i18n/lang-*.ts`),
 *   `{prefix, files}` — its chunk and what that imports beyond the boot set,
 *   and how the chunk's name starts in any build — for the worker to precache
 *   the languages the browser shows (vite.config.ts `languageChunks`);
 * - `BUILD`, last: the first 16 hex digits of the sha256 of the worker with
 *   everything above filled in, which names the build's own cache. Any change
 *   to the worker — its code, or any of its tables — gives the next build a
 *   cache of its own, so installing it never writes to the cache the worker
 *   before it opens the app from.
 *
 * The worker serves and caches an asset only when its bytes have the sha256
 * listed here, and keeps an offline shell only when it is this one, so
 * nothing written into the browser's Cache Storage — by a page, or by an
 * earlier delivery — outlives the next worker. Its own bytes are the only
 * thing it trusts; `scripts/web-manifest.mjs` refuses a build whose table
 * disagrees with its files, and `scripts/verify-web.mjs` checks it against
 * the attested manifest (docs/web-integrity.md).
 */
export type LanguageFiles = Record<
  string,
  {
    prefix: string;
    files: string[];
    /** Cloud-only translation chunk (`lang-cloud-*.ts`), precached only when served by a hub. */
    cloud?: { prefix: string; files: string[] };
  }
>;

/**
 * droppen.app's canonical machine (API) origin: the marker its cloud builds
 * write (`build/cloud-mode.ts`'s default), and what `public/sw.js` names as
 * `CANONICAL_HUB` in every build — the build refuses a worker that names
 * another, so leaving `HUB_ORIGIN` empty for it is never a mistake.
 */
export const CANONICAL_HUB = "wss://api.droppen.app";

export function fillServiceWorker(dir: string, boot: readonly string[], opts: { hubOrigin?: string; cloudBoot?: readonly string[]; languages?: LanguageFiles } = {}): void {
  const file = join(dir, "sw.js");
  let text = readFileSync(file, "utf8");
  const canonical = `const CANONICAL_HUB = ${JSON.stringify(CANONICAL_HUB)};`;
  if (!text.includes(canonical)) throw new Error(`${file} has no \`${canonical}\``);
  const otherHub = opts.hubOrigin && opts.hubOrigin !== CANONICAL_HUB ? opts.hubOrigin : "";
  const integrity: Record<string, string> = {};
  for (const path of filesUnder(dir, "assets")) integrity[`/${path}`] = sha256(readFileSync(join(dir, path)));
  const shell = readFileSync(join(dir, "index.html"));
  const fills: [marker: string, value: string][] = [
    ["const PRECACHE = [];", `const PRECACHE = ${JSON.stringify(boot)};`],
    ["const PRECACHE_CLOUD = [];", `const PRECACHE_CLOUD = ${JSON.stringify(opts.cloudBoot ?? [])};`],
    ["const INTEGRITY = {};", `const INTEGRITY = ${JSON.stringify(integrity)};`],
    ['const SHELL_SHA256 = "";', `const SHELL_SHA256 = ${JSON.stringify(sha256(shell))};`],
    ["const SHELL_SCRIPTS = [];", `const SHELL_SCRIPTS = ${JSON.stringify(inlineScriptSources(shell.toString("utf8")))};`],
    ['const HUB_ORIGIN = "";', `const HUB_ORIGIN = ${JSON.stringify(otherHub)};`],
    ["const LANGUAGES = {};", `const LANGUAGES = ${JSON.stringify(opts.languages ?? {})};`],
  ];
  for (const [marker, value] of fills) {
    if (!text.includes(marker)) throw new Error(`${file} has no \`${marker}\` to fill in`);
    // A function, so nothing in the value is read as a replacement pattern.
    text = text.replace(marker, () => value);
  }
  const build = 'const BUILD = "";';
  if (!text.includes(build)) throw new Error(`${file} has no \`${build}\` to fill in`);
  text = text.replace(build, () => `const BUILD = ${JSON.stringify(sha256(Buffer.from(text, "utf8")).slice(0, 16))};`);
  writeFileSync(file, text);
}

/**
 * The CSP hash sources of `html`'s inline scripts — every `<script …>` whose
 * tag has no `src=`, its text up to `</script>` — in order, as a hub computes
 * them for its policy and scripts/verify-web.mjs reads them.
 */
export function inlineScriptSources(html: string): string[] {
  const out: string[] = [];
  let rest = html;
  for (;;) {
    const start = rest.indexOf("<script");
    if (start < 0) break;
    const openEnd = rest.indexOf(">", start);
    if (openEnd < 0) break;
    const close = rest.indexOf("</script>", openEnd + 1);
    if (close < 0) break;
    if (!rest.slice(start, openEnd).includes("src=")) out.push(`'sha256-${createHash("sha256").update(rest.slice(openEnd + 1, close)).digest("base64")}'`);
    rest = rest.slice(close + "</script>".length);
  }
  return out;
}

function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

/** Every file under `dir/sub`, as `sub/…` paths sorted bytewise (what the manifest sorts by). */
function filesUnder(dir: string, sub: string): string[] {
  const out: string[] = [];
  const walk = (rel: string) => {
    for (const entry of readdirSync(join(dir, rel), { withFileTypes: true })) {
      const path = `${rel}/${entry.name}`;
      if (entry.isDirectory()) walk(path);
      else if (entry.isFile()) out.push(path);
      else throw new Error(`${join(dir, path)}: neither a file nor a directory`);
    }
  };
  walk(sub);
  return out.sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
}
