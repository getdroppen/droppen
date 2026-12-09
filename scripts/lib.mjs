// Small repository-script helpers shared by `scripts/check-*.mjs`.
import { existsSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

/** Recursively collect file paths under `dir` whose filename satisfies `match`. */
export function walkFiles(dir, match) {
  if (!existsSync(dir)) return [];
  const out = [];
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...walkFiles(path, match));
    else if (match(name, path)) out.push(path);
  }
  return out;
}
