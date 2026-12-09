/**
 * Return `localStorage` when available and usable, else `null` (Node tests,
 * restricted iframes, or browsers that throw `SecurityError` on access).
 */
export function safeLocalStorage(): Storage | null {
  try {
    const s = typeof window !== "undefined" ? window.localStorage : globalThis.localStorage;
    return s && typeof s.getItem === "function" ? s : null;
  } catch {
    return null;
  }
}
