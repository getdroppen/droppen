/**
 * What `scripts/product-shots.mjs` does without a browser: which pictures were
 * asked for, how a finished set gets into the repository, and which files draw
 * the app in them.
 */
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

/**
 * What was asked for of each kind in `all`, each thing once; all of a kind
 * nobody named. `whole`: that is everything there is.
 */
export function choose(asked, all) {
  const chosen = {};
  for (const [kind, known] of Object.entries(all)) {
    chosen[kind] = [...new Set(asked[kind] ?? known)];
    for (const one of chosen[kind]) if (!known.includes(one)) throw new Error(`Unknown --${kind} ${one}. One of: ${known.join(", ")}`);
  }
  return { ...chosen, whole: Object.keys(all).every((kind) => chosen[kind].length === all[kind].length) };
}

/**
 * `make` fills a folder of its own; only when all of it is done does what it
 * made go where `places` says (a name in that folder → a path). When it fails,
 * everything stays as it was.
 */
export async function replaceTogether(places, make) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "product-shots-"));
  try {
    await make(dir);
    for (const [name, place] of Object.entries(places)) {
      if (fs.existsSync(path.join(dir, name))) fs.cpSync(path.join(dir, name), place, { recursive: true });
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** Every folder of `web/src` with something in it that can be seen in a picture. */
const UI = [
  "index.css",
  "app",
  "components",
  "features/accounts", // how much is left, over the composer
  "features/cloud",
  "features/machines",
  "features/screens", // the split screen, and its mark in the rail
  "features/sessions",
  "features/terminals",
  "features/voice-input", // the microphone
];

/** The files that draw the app in the pictures, as paths from `src`. */
export function uiFiles(src) {
  const files = UI.flatMap((at) => (fs.statSync(path.join(src, at)).isFile() ? [at] : fs.readdirSync(path.join(src, at), { recursive: true }).map((file) => path.join(at, file))));
  return files.filter((file) => /\.(tsx|css)$/.test(file));
}

/** A short digest of each of them. */
export function uiDigests(src) {
  return uiFiles(src).map((file) => createHash("sha256").update(fs.readFileSync(path.join(src, file))).digest("hex").slice(0, 8));
}
