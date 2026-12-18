/*
 * Which sessions a machine's offline copies (`mirror.ts`) keep and follow
 * besides the one in view: the last few opened on this device, and the most
 * recently updated.
 */
import type { components } from "@/api/schema";

type SessionSummary = components["schemas"]["SessionSummary"];

/** Sessions opened on this device whose copies are kept. */
export const KEPT_OPENED = 20;
/** The most recently updated sessions kept warm (followed, and kept). */
export const WARM_SESSIONS = 5;

export interface OpenedRef {
  source: string;
  id: string;
  hex: string;
}

/** The opened list after `ref` was opened again: most recent first, at most `keep`. */
export function nextOpened(list: readonly OpenedRef[], ref: OpenedRef, keep = KEPT_OPENED): OpenedRef[] {
  return [ref, ...list.filter((o) => o.hex !== ref.hex)].slice(0, keep);
}

/** Merge this page's opened list over the stored one, by stream: this page's first, at most `keep`. */
export function mergeOpened<T extends { hex: string }>(mine: readonly T[], theirs: readonly T[], keep = KEPT_OPENED): T[] {
  const out: T[] = [];
  for (const o of [...mine, ...theirs]) if (!out.some((x) => x.hex === o.hex)) out.push(o);
  return out.slice(0, keep);
}

/** The `n` most recently updated rows. */
export function warmRows(rows: readonly SessionSummary[], n = WARM_SESSIONS): SessionSummary[] {
  return [...rows].sort((a, b) => b.updatedAt.localeCompare(a.updatedAt)).slice(0, n);
}
