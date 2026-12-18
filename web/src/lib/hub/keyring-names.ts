/*
 * The keyring's names (`keyring.ts`): what a blob is and who wrote it, as
 * the hub takes them, and parsed back.
 */
import { hex } from "@/lib/e2e";

/** The recovery key a package is sealed to, as its keyring name says it: the first 8 bytes of `RSK`, in hex. */
export function recoveryTag(rsk: Uint8Array): string {
  return hex(rsk.slice(0, 8));
}

/**
 * Keyring names (`PUT /v1/keys/<name>`): what a blob is — its *base* — and,
 * as the last segment, the device that wrote it (`<base>/<writer>`, or
 * `<base>/<writer>.<suffix>` for a second try). M2 re-review: names were
 * free for any full device to take first, so a stolen device could squat the
 * next rotation's names before it was removed; the hub now takes a name only
 * from the device it ends with, and only for epochs the chain has committed.
 */
export const keyName = {
  machine: (machine: string, mkEpoch: number, ukEpoch: number) => `mk/${machine}/${mkEpoch}/${ukEpoch}`,
  recovery: (ukEpoch: number, sender: string, rsk: Uint8Array) => `rk/${ukEpoch}/${sender}/${recoveryTag(rsk)}`,
  /** `base` as written by `writer` (`suffix` for a retry under a new name). */
  written: (base: string, writer: string, suffix?: string) => `${base}/${writer}${suffix ? `.${suffix}` : ""}`,
};

export type KeyNameParts = (
  | { kind: "machine"; machine: string; mkEpoch: number; ukEpoch: number }
  /** `tag`: the recovery key's tag (`null` for a name from before tags). */
  | { kind: "recovery"; ukEpoch: number; sender: string; tag: string | null }
) & {
  /** The blob's base name (the name without its writer). */
  base: string;
  /** The device that wrote it, as its name says (`null`: a name from before writers). */
  writer: string | null;
};

const NAME = /^[a-z0-9._/-]{1,128}$/;

/** What the hub accepts as a key name. */
export function validKeyName(name: string): boolean {
  return NAME.test(name) && !name.includes("..");
}

function epochPart(text: string | undefined): number | null {
  if (!text || !/^\d{1,10}$/.test(text)) return null;
  const n = Number(text);
  return n <= 0xffff_ffff ? n : null;
}

/** A name's last segment as its writer: `<writer>` or `<writer>.<suffix>`. */
function writerPart(text: string | undefined): string | null {
  if (!text) return null;
  const writer = text.split(".")[0]!;
  return writer ? writer : null;
}

export function parseKeyName(name: string): KeyNameParts | null {
  const parts = name.split("/");
  if (parts[0] === "mk" && (parts.length === 4 || parts.length === 5) && parts[1]) {
    const mkEpoch = epochPart(parts[2]);
    const ukEpoch = epochPart(parts[3]);
    const writer = parts.length === 5 ? writerPart(parts[4]) : null;
    if (mkEpoch !== null && ukEpoch !== null && (parts.length === 4 || writer)) {
      return { kind: "machine", machine: parts[1], mkEpoch, ukEpoch, base: parts.slice(0, 4).join("/"), writer };
    }
  }
  if (parts[0] === "rk" && parts.length >= 3 && parts.length <= 5 && parts[2]) {
    const ukEpoch = epochPart(parts[1]);
    const tag = parts.length >= 4 ? (/^[0-9a-f]{16}$/.test(parts[3]!) ? parts[3]! : undefined) : null;
    const writer = parts.length === 5 ? writerPart(parts[4]) : null;
    // A package's sender is the device that wrote it.
    if (parts.length === 5 && writer !== parts[2]) return null;
    if (ukEpoch !== null && tag !== undefined) return { kind: "recovery", ukEpoch, sender: parts[2], tag, base: parts.slice(0, 4).join("/"), writer };
  }
  return null;
}
