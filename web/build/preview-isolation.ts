import { existsSync, realpathSync } from "node:fs";
import { resolve, sep } from "node:path";
import type { Plugin } from "vite";

function inside(candidate: string, dir: string): boolean {
  return candidate === dir || candidate.startsWith(dir + sep);
}

function cleanModulePath(id: string): string | null {
  if (!id || id.startsWith("\0")) return null;
  const bare = id.split(/[?#]/, 1)[0] ?? "";
  if (!bare) return null;
  const normalized = resolve(bare);
  if (existsSync(normalized)) {
    try {
      return realpathSync(normalized);
    } catch {
      return normalized;
    }
  }
  return normalized;
}

/**
 * Fail the production Vite build if any module under `web/fixtures/` or
 * `web/preview/` enters the module graph (whether via relative path, `@/`
 * alias traversal, Vite root-absolute path, CSS `@import`, `import.meta.glob`,
 * or `new URL(..., import.meta.url)`).
 *
 * Pure build-time guard: never transforms modules or emits files, so
 * production `web/dist` remains byte-identical.
 */
export function guardPreviewIsolation(): Plugin {
  let forbiddenDirs: string[] = [];

  const checkId = (id: string): string | null => {
    const clean = cleanModulePath(id);
    if (!clean) return null;
    for (const dir of forbiddenDirs) {
      if (inside(clean, dir)) return clean;
    }
    return null;
  };

  return {
    name: "droppen-guard-preview-isolation",
    apply: "build",
    enforce: "pre",
    configResolved(config) {
      const root = config.root;
      const dirs = [resolve(root, "fixtures"), resolve(root, "preview")];
      forbiddenDirs = dirs.map((d) => (existsSync(d) ? realpathSync(d) : d));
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
    generateBundle() {
      for (const id of this.getModuleIds()) {
        const hit = checkId(id);
        if (hit) {
          this.error(
            `[preview-isolation] Production bundle module graph contains preview/fixture module: ${hit}`,
          );
        }
      }
    },
  };
}
