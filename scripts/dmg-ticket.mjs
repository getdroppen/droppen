#!/usr/bin/env node
// Whether a disk image is what was signed, and carries a notarisation ticket
// made out to that very signature, read from the file alone: no Mac, no
// network, no dependencies.
//
//   node scripts/dmg-ticket.mjs <file.dmg>
//
// It follows the chain from the bytes to the ticket: every byte of the image
// outside its signature hashes to what the signature's code directory says,
// and the ticket stapled into the signature lists that code directory (its
// cdhash). A damaged image, one that was never notarised, and one with the
// ticket of another are refused.
//
// This is a check of structure, not of who made it. It does not check Apple's
// signature on the ticket, nor the certificate the image is signed with, so
// anyone could write a file that passes: `xcrun stapler validate` and `spctl`
// check those, on a Mac. Where there is none, scripts/publish-release.sh
// takes only a DMG whose sha256 it has from somewhere it trusts, and runs this
// besides.
//
// Apple does not document the ticket's layout. This is the one in the disk
// images of our releases; anything else is refused.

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
// The code directory: a header, then its hashes, the special ones before the
// one of the data; the sixth special one is of the trailer.
const DIRECTORY_HEADER = 44;
const HASH_SHA256 = 2;
const HASH_LENGTH = 32;
const SPECIAL_TRAILER = 6;
// The ticket, little-endian: a header with the lengths of the certificates and
// the payload that follow it, and then the signature over the payload. The
// payload: a header with the number of records, and the records, each a hash
// type and a cdhash.
const TICKET_HEADER = 16;
const PAYLOAD_HEADER = 24;
const CDHASH_LENGTH = 20;
const RECORD = 1 + CDHASH_LENGTH;

const sha256 = (bytes) => createHash("sha256").update(bytes).digest();

/** The SHA-256 cdhashes a ticket lists. */
function ticketedHashes(ticket) {
  const unknown = () => new Error("its notarisation ticket is not in the format known here");
  if (ticket.length < TICKET_HEADER || ticket.toString("latin1", 0, 4) !== "s8ch" || ticket.readUInt32LE(4) !== 1) throw unknown();
  const from = TICKET_HEADER + ticket.readUInt32LE(8);
  const length = ticket.readUInt32LE(12);
  // Something must follow the payload: its signature.
  if (from === TICKET_HEADER || length < PAYLOAD_HEADER || from + length >= ticket.length) throw unknown();
  const payload = ticket.subarray(from, from + length);
  if (payload.toString("latin1", 0, 4) !== "g8tk" || payload.readUInt16LE(4) !== 2 || payload.readUInt16LE(6) !== CDHASH_LENGTH) throw unknown();
  const count = payload.readUInt32LE(8);
  if (count === 0 || PAYLOAD_HEADER + count * RECORD !== length) throw unknown();
  const records = Array.from({ length: count }, (_, i) => payload.subarray(PAYLOAD_HEADER + i * RECORD, PAYLOAD_HEADER + (i + 1) * RECORD));
  return records.filter((record) => record[0] === HASH_SHA256).map((record) => record.subarray(1));
}

/** The cdhash the image's ticket names; throws with the reason when it has none. */
export function ticketedCdhash(image) {
  const start = image.length - TRAILER;
  if (start < 0 || image.toString("latin1", start, start + 4) !== "koly") throw new Error("not a disk image (no trailer)");
  const trailer = Buffer.from(image.subarray(start));
  const at = Number(trailer.readBigUInt64BE(SIGNATURE_OFFSET));
  const length = Number(trailer.readBigUInt64BE(SIGNATURE_LENGTH));
  if (length === 0) throw new Error("not signed");
  if (length < 12 || at + length > start) throw new Error("its signature is outside the file");
  if (at + length !== start) throw new Error("there is something between its signature and its trailer");

  const signature = image.subarray(at, start);
  if (signature.readUInt32BE(0) !== SUPER_BLOB) throw new Error("its signature is not one macOS writes");
  const count = signature.readUInt32BE(8);
  const blobs = 12 + count * 8;
  if (signature.readUInt32BE(4) !== length || blobs > length) throw new Error("its signature is cut short");
  const index = Array.from({ length: count }, (_, i) => [signature.readUInt32BE(12 + i * 8), signature.readUInt32BE(16 + i * 8)]);
  const blob = (slot, magic, what) => {
    const offsets = index.filter(([type]) => type === slot).map(([, offset]) => offset);
    if (offsets.length > 1) throw new Error(`more than one ${what} in its signature`);
    const [offset] = offsets;
    if (offset === undefined || offset < blobs || offset + 8 > length) throw new Error(`no ${what} in its signature`);
    const size = signature.readUInt32BE(offset + 4);
    if (signature.readUInt32BE(offset) !== magic || size <= 8 || offset + size > length) throw new Error(`no ${what} in its signature`);
    return signature.subarray(offset, offset + size);
  };

  const directory = blob(SLOT_CODE_DIRECTORY, CODE_DIRECTORY, "code directory");
  blob(SLOT_CMS_SIGNATURE, WRAPPER, "certificate signature (ad hoc, or none)");
  const ticket = blob(SLOT_TICKET, WRAPPER, "stapled notarisation ticket").subarray(8);

  // The code directory of an image has one hash, a page size of 0: of
  // everything before the signature.
  if (directory.length < DIRECTORY_HEADER || directory[36] !== HASH_LENGTH || directory[37] !== HASH_SHA256) throw new Error("its code directory is not a SHA-256 one");
  const hashes = directory.readUInt32BE(16);
  const special = directory.readUInt32BE(24);
  if (directory.readUInt32BE(28) !== 1 || directory[39] !== 0 || directory.readUInt32BE(32) !== at) throw new Error("its code directory does not cover the image with one hash");
  if (special < SPECIAL_TRAILER || hashes - special * HASH_LENGTH < DIRECTORY_HEADER || hashes + HASH_LENGTH > directory.length) throw new Error("its code directory's hashes are outside it");
  const hash = (slot) => directory.subarray(hashes + slot * HASH_LENGTH, hashes + (slot + 1) * HASH_LENGTH);
  if (!sha256(image.subarray(0, at)).equals(hash(0))) throw new Error("its data is not what was signed");
  // The trailer was signed before it could say how long the signature is.
  trailer.writeBigUInt64BE(0n, SIGNATURE_LENGTH);
  if (!sha256(trailer).equals(hash(-SPECIAL_TRAILER))) throw new Error("its trailer is not what was signed");

  const cdhash = sha256(directory).subarray(0, CDHASH_LENGTH);
  if (!ticketedHashes(ticket).some((listed) => listed.equals(cdhash))) throw new Error("its notarisation ticket is for another file");
  return cdhash.toString("hex");
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const file = process.argv[2];
  if (!file || process.argv.length > 3) {
    console.error("usage: dmg-ticket.mjs <file.dmg>");
    process.exit(2);
  }
  try {
    console.log(`ok: ${file} is what was signed, and its notarisation ticket names it (cdhash ${ticketedCdhash(readFileSync(file))})`);
  } catch (error) {
    console.error(`dmg-ticket: ${file}: ${error.message}`);
    process.exit(1);
  }
}
