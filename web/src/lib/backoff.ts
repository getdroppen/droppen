/**
 * Shared exponential backoff helpers used by websocket reconnects, screen sync,
 * and cloud stream retries.
 */

/** Capped exponential delay: `min(baseMs * 2 ** max(0, attempt), maxMs)`. */
export function expBackoff(attempt: number, baseMs: number, maxMs: number): number {
  return Math.min(baseMs * 2 ** Math.max(0, attempt), maxMs);
}

/**
 * Equal-jitter exponential delay: half fixed, half random in `[0.5 * cap, cap]`,
 * rounded to an integer millisecond. Keeps the ceiling honest while preventing
 * thundering herds across tabs or panes.
 */
export function jitteredBackoff(
  attempt: number,
  baseMs: number,
  maxMs: number,
  random: () => number = Math.random,
): number {
  const ceiling = expBackoff(attempt, baseMs, maxMs);
  return Math.round(ceiling * (0.5 + random() * 0.5));
}
