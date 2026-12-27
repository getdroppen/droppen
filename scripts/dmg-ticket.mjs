#!/usr/bin/env node
// Whether a disk image is signed and carries Apple's notarisation ticket for
// that very signature, read from the file alone: no Mac, no network, no
// dependencies.
//
//   node scripts/dmg-ticket.mjs <file.dmg>
//
// It follows the chain from the bytes to the ticket: the image's data hashes
// to what its code directory says, and the ticket stapled into the signature
// names that code directory (its cdhash). It does not check Apple's signature
// on the ticket, nor who signed the image: `xcrun stapler validate` and
// `spctl` do, on a Mac. scripts/publish-release.sh runs this where there is
// none, on a DMG whose sha256 is one that passed both on a Mac.

import { createHash } from "node:crypto";
import { readFileSync, realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

// A disk image ends in a 512-byte trailer, all of it big-endian.
const TRAILER = 512;
const SIGNATURE_OFFSET = 296;
const SIGNATURE_LENGTH = 304;
// The signature is a "super blob": an index of (slot, offset), then the blobs,
// each with its own magic and length.
const SUPER_BLOB = 0xfade0cc0;
const CODE_DIRECTORY = 0xfade0c02;
const WRAPPER = 0xfade0b01;
const SLOT_CODE_DIRECTORY = 0;
const SLOT_CMS_SIGNATURE = 0x10000;
const SLOT_TICKET = 0x10002;
const HASH_SHA256 = 2;

/** The cdhash the image's ticket names; throws with the reason when it has none. */
export function ticketedCdhash(image) {
  const start = image.length - TRAILER;
  if (start < 0 || image.toString("latin1", start, start + 4) !== "koly") throw new Error("not a disk image (no trailer)");
  const trailer = image.subarray(start);
  const at = Number(trailer.readBigUInt64BE(SIGNATURE_OFFSET));
  const length = Number(trailer.readBigUInt64BE(SIGNATURE_LENGTH));
  if (length === 0) throw new Error("not signed");
  if (length < 12 || at + length > start) throw new Error("its signature is outside the file");

  const signature = image.subarray(at, at + length);
  if (signature.readUInt32BE(0) !== SUPER_BLOB) throw new Error("its signature is not one macOS writes");
  const count = signature.readUInt32BE(8);
  if (12 + count * 8 > length) throw new Error("its signature is cut short");
  const blob = (slot, magic, what) => {
    for (let i = 0; i < count; i++) {
      if (signature.readUInt32BE(12 + i * 8) !== slot) continue;
      const offset = signature.readUInt32BE(16 + i * 8);
      if (offset + 8 > length) break;
      const size = signature.readUInt32BE(offset + 4);
      if (signature.readUInt32BE(offset) !== magic || size <= 8 || offset + size > length) break;
      return signature.subarray(offset, offset + size);
    }
    throw new Error(`no ${what} in its signature`);
  };

  const directory = blob(SLOT_CODE_DIRECTORY, CODE_DIRECTORY, "code directory");
  blob(SLOT_CMS_SIGNATURE, WRAPPER, "certificate signature (ad hoc, or none)");
  const ticket = blob(SLOT_TICKET, WRAPPER, "stapled notarisation ticket");

  // The code directory of an image has one hash, of everything before the
  // signature.
  if (directory.length < 44 || directory[37] !== HASH_SHA256) throw new Error("its code directory is not a SHA-256 one");
  const hashes = directory.readUInt32BE(16);
  const slots = directory.readUInt32BE(28);
  const limit = directory.readUInt32BE(32);
  if (slots !== 1 || limit !== at || hashes + 32 > directory.length) throw new Error("its code directory does not cover the image with one hash");
  const data = createHash("sha256").update(image.subarray(0, limit)).digest();
  if (!data.equals(directory.subarray(hashes, hashes + 32))) throw new Error("its data is not what was signed");

  const cdhash = createHash("sha256").update(directory).digest().subarray(0, 20);
  if (!ticket.includes(cdhash)) throw new Error("its notarisation ticket is for another file");
  return cdhash.toString("hex");
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const file = process.argv[2];
  if (!file || process.argv.length > 3) {
    console.error("usage: dmg-ticket.mjs <file.dmg>");
    process.exit(2);
  }
  try {
    console.log(`ok: ${file} is signed, and its notarisation ticket names it (cdhash ${ticketedCdhash(readFileSync(file))})`);
  } catch (error) {
    console.error(`dmg-ticket: ${file}: ${error.message}`);
    process.exit(1);
  }
}
