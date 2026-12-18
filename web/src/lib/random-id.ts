/** What a page's `crypto` offers, either part of which may be missing. */
export type RandomSource = Partial<Pick<Crypto, "getRandomValues" | "randomUUID">>;

/**
 * A UUID v4, without needing a secure context.
 *
 * `crypto.randomUUID` only exists on HTTPS and localhost, and this app is just
 * as often reached over plain HTTP on a LAN; `getRandomValues` is available on
 * both. `Math.random` is the last resort for an environment with neither.
 */
export function randomUuid(source: RandomSource | undefined = globalThis.crypto): string {
  if (typeof source?.randomUUID === "function") return source.randomUUID();
  const bytes = new Uint8Array(16);
  if (source?.getRandomValues) source.getRandomValues(bytes);
  else for (let i = 0; i < 16; i++) bytes[i] = Math.floor(Math.random() * 256);
  bytes[6] = (bytes[6]! & 0x0f) | 0x40;
  bytes[8] = (bytes[8]! & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
