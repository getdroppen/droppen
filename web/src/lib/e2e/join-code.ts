/*
 * Join codes: a device of the account shows a QR code, and the phone that
 * opens it joins (docs/passkeys.md §3.11). The code is a link to `/join`
 * with the account key's fingerprint and a 128-bit secret after the `#`,
 * which no browser sends to a server:
 *
 *   https://my.droppen.app/join#J1-<fingerprint>-<secret>   (base32)
 *
 * Both ends make the same two things out of the secret, each under a label of
 * its own:
 * - the token the hub knows the code by, `HMAC(secret, "rh/v1 join-token")[..16]`;
 * - the 8-digit pairing code of the CPace run that authenticates the phone's
 *   keys to the device (`pake.ts`). Never from the token: the hub has that one.
 *
 * The fingerprint is for the phone: the chain it is served is the account's
 * whose device showed the code, or it stops.
 */
import { type Bytes, base32, bytes, copy, fromBase32, hex, utf8 } from "./bytes";
import { hmac } from "./identity";

export interface JoinCode {
  accountFingerprint: Bytes;
  secret: Bytes;
}

export const JOIN_CODE_PREFIX = "J1";
const JOIN_TOKEN_LABEL = "rh/v1 join-token";
const JOIN_PAIRING_LABEL = "rh/v1 join-pairing-code";
/** The digits of a pairing code. */
const PAIRING_DIGITS = 8;

export function generateJoinCode(accountFingerprint: Uint8Array): JoinCode {
  return { accountFingerprint: copy(accountFingerprint), secret: crypto.getRandomValues(bytes(16)) };
}

/** `code` as the link carries it, after the `#`. */
export function formatJoinCode(code: JoinCode): string {
  return `${JOIN_CODE_PREFIX}-${base32(code.accountFingerprint)}-${base32(code.secret)}`;
}

/** What {@link formatJoinCode} wrote (in any case, blanks around it), or `null`: a link cut short, or none. */
export function parseJoinCode(text: string): JoinCode | null {
  const parts = text.trim().replace(/^#/, "").split("-");
  if (parts.length !== 3 || parts[0]!.toUpperCase() !== JOIN_CODE_PREFIX) return null;
  const accountFingerprint = fromBase32(parts[1]!);
  const secret = fromBase32(parts[2]!);
  return accountFingerprint?.length === 16 && secret?.length === 16 ? { accountFingerprint, secret } : null;
}

/** What the hub is given for the code, as hex: it never sees the secret. */
export async function joinToken(code: Pick<JoinCode, "secret">): Promise<string> {
  return hex((await hmac(code.secret, utf8(JOIN_TOKEN_LABEL))).slice(0, 16));
}

/** The 8 digits both ends run CPace with: the MAC's first 8 bytes, big-endian, modulo 10⁸ (`BigInt`: past what a `Number` holds). */
export async function joinPairingCode(code: Pick<JoinCode, "secret">): Promise<string> {
  const mac = await hmac(code.secret, utf8(JOIN_PAIRING_LABEL));
  const n = new DataView(mac.buffer, mac.byteOffset, mac.byteLength).getBigUint64(0);
  return (n % 10n ** BigInt(PAIRING_DIGITS)).toString().padStart(PAIRING_DIGITS, "0");
}

/** Forget the secret: the code is over. */
export function forgetJoinCode(code: JoinCode): void {
  code.secret.fill(0);
}
