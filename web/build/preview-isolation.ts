import { existsSync, readFileSync, realpathSync } from "node:fs";
import { dirname, isAbsolute, resolve, sep } from "node:path";
import type { Plugin } from "vite";

export interface GuardPreviewIsolationOptions {
  /** Override the `web/` root directory (used so worker sub-builds share the exact same root). */
  readonly webRoot?: string;
}

const CSS_IMPORT_RE = /@import\s+(?:url\(\s*)?(?:["']([^"']+)["']|([^)"'\s;]+))\s*\)?/gm;
const CSS_URL_RE = /\burl\(\s*(?:["']([^"']+)["']|([^)"'\s]+))\s*\)/gm;
const NEW_URL_IMPORT_META_RE = /\bnew\s+URL\s*\(\s*["'`]([^"'`]+)["'`]\s*,\s*import\.meta\.url\s*,?\s*\)/gm;
const JS_LIKE_EXT_RE = /\.(?:[cm]?[jt]sx?)$/;
const EXTERNAL_SCHEME_RE = /^(?:data:|https?:|mailto:|blob:|#)/i;

function inside(candidate: string, dir: string): boolean {
  return candidate === dir || candidate.startsWith(dir + sep);
}

function realOrResolved(candidate: string): string {
  const normalized = resolve(candidate);
  if (existsSync(normalized)) {
    try {
      return realpathSync(normalized);
    } catch {
      return normalized;
    }
  }
  return normalized;
}

function cleanModulePath(id: string, baseDir: string): string | null {
  if (!id || id.startsWith("\0")) return null;
  const bare = id.split(/[?#]/, 1)[0] ?? "";
  if (!bare || EXTERNAL_SCHEME_RE.test(bare)) return null;
  const abs = isAbsolute(bare) ? bare : resolve(baseDir, bare);
  return realOrResolved(abs);
}

function resolveRefTarget(rawSpec: string, importerFile: string, webRoot: string): string | null {
  const trimmed = rawSpec.trim();
  if (!trimmed || EXTERNAL_SCHEME_RE.test(trimmed)) return null;
  const bare = trimmed.split(/[?#]/, 1)[0] ?? "";
  if (!bare) return null;
  if (bare.startsWith("@/")) return realOrResolved(resolve(webRoot, "src", bare.slice(2)));
  if (bare.startsWith("/")) return realOrResolved(resolve(webRoot, bare.slice(1)));
  if (bare.startsWith(".")) return realOrResolved(resolve(dirname(importerFile), bare));
  return null;
}

function stripCssComments(text: string): string {
  return text.replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, " "));
}

/** Strip `//` and `/* *\/` comments while keeping string and template literals intact. */
function stripJsComments(text: string): string {
  let out = "";
  let i = 0;
  const n = text.length;
  while (i < n) {
    const ch = text[i]!;
    const next = text[i + 1];
    if (ch === "'" || ch === '"' || ch === "`") {
      const quote = ch;
      out += ch;
      i += 1;
      while (i < n) {
        const c = text[i]!;
        out += c;
        if (c === "\\" && i + 1 < n) {
          out += text[i + 1]!;
          i += 2;
          continue;
        }
        i += 1;
        if (c === quote) break;
      }
      continue;
    }
    if (ch === "/" && next === "/") {
      while (i < n && text[i] !== "\n") {
        out += " ";
        i += 1;
      }
      continue;
    }
    if (ch === "/" && next === "*") {
      out += "  ";
      i += 2;
      while (i < n && !(text[i] === "*" && text[i + 1] === "/")) {
        out += text[i] === "\n" ? "\n" : " ";
        i += 1;
      }
      if (i + 1 < n) {
        out += "  ";
        i += 2;
      }
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

/**
 * Fail the production Vite build (both the main bundle and any `worker.plugins`
 * sub-builds) if any file under `web/fixtures/` or `web/preview/` enters the
 * module graph, watched-file set, emitted asset origins, CSS `@import`/`url()`,
 * or `new URL(..., import.meta.url)` asset/worker references.
 *
 * Pure read-only build guard: never transforms modules or emits files, so
 * production `web/dist` remains byte-identical. Source-level checks (such as
 * Tailwind `@source`, unused files, type escape hatches, and synthetic emails)
 * are enforced statically by `pnpm check:preview`.
 */
export function guardPreviewIsolation(options: GuardPreviewIsolationOptions = {}): Plugin {
  let resolvedRoot = "";
  let forbiddenDirs: string[] = [];

  const isForbiddenPath = (candidate: string | null): string | null => {
    if (!candidate) return null;
    for (const dir of forbiddenDirs) {
      if (inside(candidate, dir)) return candidate;
    }
    return null;
  };

  const checkId = (id: string): string | null => isForbiddenPath(cleanModulePath(id, resolvedRoot));

  return {
    name: "droppen-guard-preview-isolation",
    apply: "build",
    enforce: "pre",
    configResolved(config) {
      const root = options.webRoot ? resolve(options.webRoot) : resolve(config.root);
      resolvedRoot = realOrResolved(root);
      const dirs = [
        resolve(root, "fixtures"),
        resolve(root, "preview"),
        resolve(resolvedRoot, "fixtures"),
        resolve(resolvedRoot, "preview"),
      ];
      forbiddenDirs = [...new Set(dirs.map((dir) => realOrResolved(dir)))];
    },
    load(id) {
      const hit = checkId(id);
      if (hit) {
        this.error(
          `[preview-isolation] Production build attempted to load preview/fixture module: ${hit}`,
        );
      }
      return null;
    },
    transform(code, id) {
      const cleanId = cleanModulePath(id, resolvedRoot);
      if (!cleanId) return null;
      const directHit = isForbiddenPath(cleanId);
      if (directHit) {
        this.error(
          `[preview-isolation] Production build attempted to transform preview/fixture module: ${directHit}`,
        );
      }
      if (cleanId.includes(`${sep}node_modules${sep}`)) return null;

      if (cleanId.endsWith(".css")) {
        const visited = new Set<string>();
        const scanCss = (cssFile: string, cssSource: string): void => {
          if (visited.has(cssFile)) return;
          visited.add(cssFile);
          const cleaned = stripCssComments(cssSource);
          for (const match of cleaned.matchAll(CSS_IMPORT_RE)) {
            const spec = match[1] ?? match[2] ?? "";
            const target = resolveRefTarget(spec, cssFile, resolvedRoot);
            const hit = isForbiddenPath(target);
            if (hit) {
              this.error(
                `[preview-isolation] Production CSS (${cssFile}) @import references preview/fixture file: ${hit}`,
              );
            }
            if (
              target &&
              target.endsWith(".css") &&
              !target.includes(`${sep}node_modules${sep}`) &&
              existsSync(target)
            ) {
              scanCss(target, readFileSync(target, "utf8"));
            }
          }
          for (const match of cleaned.matchAll(CSS_URL_RE)) {
            const spec = match[1] ?? match[2] ?? "";
            const hit = isForbiddenPath(resolveRefTarget(spec, cssFile, resolvedRoot));
            if (hit) {
              this.error(
                `[preview-isolation] Production CSS (${cssFile}) url() references preview/fixture file: ${hit}`,
              );
            }
          }
        };
        scanCss(cleanId, code);
      } else if (JS_LIKE_EXT_RE.test(cleanId)) {
        const cleaned = stripJsComments(code);
        for (const match of cleaned.matchAll(NEW_URL_IMPORT_META_RE)) {
          const spec = match[1] ?? "";
          const hit = isForbiddenPath(resolveRefTarget(spec, cleanId, resolvedRoot));
          if (hit) {
            this.error(
              `[preview-isolation] Production module (${cleanId}) new URL(..., import.meta.url) references preview/fixture file: ${hit}`,
            );
          }
        }
      }
      return null;
    },
    generateBundle(_options, bundle) {
      for (const id of this.getModuleIds()) {
        const hit = checkId(id);
        if (hit) {
          this.error(
            `[preview-isolation] Production bundle module graph contains preview/fixture module: ${hit}`,
          );
        }
      }
      if (typeof this.getWatchFiles === "function") {
        for (const file of this.getWatchFiles()) {
          const hit = checkId(file);
          if (hit) {
            this.error(
              `[preview-isolation] Production build watched preview/fixture file: ${hit}`,
            );
          }
        }
      }
      if (bundle) {
        for (const output of Object.values(bundle)) {
          if (output.type !== "asset") continue;
          const origins = [
            ...(output.originalFileNames ?? []),
            ...(output.originalFileName ? [output.originalFileName] : []),
          ];
          for (const origin of origins) {
            const hit = checkId(origin);
            if (hit) {
              this.error(
                `[preview-isolation] Production bundle emitted asset from preview/fixture file: ${hit}`,
              );
            }
          }
        }
      }
    },
  };
}
