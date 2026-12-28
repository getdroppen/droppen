// Tests for scripts/dmg-ticket.mjs: `node --test scripts/dmg-ticket.test.mjs`.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { dmgImage } from "./dmg-ticket.fixture.mjs";
import { ticketedCdhash } from "./dmg-ticket.mjs";

const refused = (image, why) => assert.throws(() => ticketedCdhash(image), why);

test("an image that is what was signed, with its own ticket", () => {
  let cdhash;
  const image = dmgImage("an image", { payload: (list) => (cdhash = list.subarray(-20).toString("hex")) });
  assert.equal(ticketedCdhash(image), cdhash);
  assert.match(cdhash, /^[0-9a-f]{40}$/);
});

test("every byte outside the signature is signed", () => {
  const data = Buffer.from("an image, all of it");
  const image = dmgImage(data);
  const start = image.length - 512;
  for (const at of [...data.keys(), ...Array.from({ length: 512 }, (_, i) => start + i)]) {
    const changed = Buffer.from(image);
    changed[at] ^= 1;
    assert.throws(() => ticketedCdhash(changed), Error, `byte ${at}`);
  }
  refused(dmgImage(data, { between: "x" }), /between its signature and its trailer/);
  refused(Buffer.concat([image, Buffer.from("x")]), /not a disk image/);
  refused(image.subarray(1), /outside the file|between its signature|not one macOS writes/);
});

test("what it needs in the signature", () => {
  refused(Buffer.from("not an image"), /not a disk image/);
  refused(Buffer.alloc(0), /not a disk image/);
  const unsigned = Buffer.alloc(512);
  unsigned.write("koly");
  refused(unsigned, /not signed/);
  refused(dmgImage("x", { without: "directory" }), /no code directory/);
  refused(dmgImage("x", { without: "certificate" }), /no certificate signature/);
  refused(dmgImage("x", { without: "ticket" }), /no stapled notarisation ticket/);
  const at = 1;
  for (const [change, why] of [
    [(b) => b.writeUInt32BE(b.readUInt32BE(at + 4) + 1, at + 4), /cut short/], // longer than it is
    [(b) => b.writeUInt32BE(12, at + 4), /cut short/],
    [(b) => b.writeUInt32BE(0xffffffff, at + 8), /cut short/], // more blobs than fit
    [(b) => b.writeUInt32BE(12, at + 16), /no code directory/], // a blob inside the index
    [(b) => b.writeUInt32BE(0xfffffff0, at + 16), /no code directory/], // and outside the file
    [(b) => b.writeUInt32BE(0, at + 20), /more than one code directory/],
  ]) {
    const image = dmgImage("x");
    change(image);
    refused(image, why);
  }
});

test("what its code directory must say", () => {
  for (const [directory, why] of [
    [(d) => (d[36] = 20), /not a SHA-256 one/],
    [(d) => (d[37] = 1), /not a SHA-256 one/],
    [(d) => (d[39] = 12), /does not cover the image with one hash/], // hashed in pages
    [(d) => d.writeUInt32BE(2, 28), /does not cover the image with one hash/],
    [(d) => d.writeUInt32BE(0, 32), /does not cover the image with one hash/],
    [(d) => d.writeUInt32BE(5, 24), /hashes are outside it/], // none of the trailer
    [(d) => d.writeUInt32BE(7, 24), /hashes are outside it/], // into the header
    [(d) => d.writeUInt32BE(0xffffffff, 24), /hashes are outside it/],
    [(d) => d.writeUInt32BE(43, 16), /hashes are outside it/],
    [(d) => d.writeUInt32BE(d.length - 31, 16), /hashes are outside it/],
    [(d) => d.fill(0, 44, 76), /its trailer is not what was signed/],
    [(d) => d.fill(0, d.length - 32), /its data is not what was signed/],
  ]) refused(dmgImage("x", { directory }), why);
});

test("what its ticket must say", () => {
  const other = createHash("sha256").update("another image").digest().subarray(0, 20);
  refused(dmgImage("x", { ticketFor: other }), /ticket is for another file/);
  // This image's cdhash is somewhere in the ticket, but it is not made out to it.
  let mine;
  dmgImage("x", { payload: (list) => (mine = Buffer.from(list.subarray(-20))) });
  refused(dmgImage("x", { ticketFor: other, ticket: (t) => mine.copy(t, 16) }), /ticket is for another file/);
  refused(dmgImage("x", { payload: (list) => (list[24 + 21] = 1) }), /ticket is for another file/); // a SHA-1 record
  const format = /not in the format known here/;
  for (const ticket of [
    (t) => t.write("s8cH"),
    (t) => t.writeUInt32LE(2, 4),
    (t) => t.writeUInt32LE(0, 8),
    (t) => t.writeUInt32LE(0xffffffff, 8),
    (t) => t.writeUInt32LE(0xffffffff, 12),
    (t) => t.writeUInt32LE(t.readUInt32LE(12) + "Apple's signature".length, 12), // no signature
  ]) refused(dmgImage("x", { ticket }), format);
  for (const payload of [
    (list) => list.write("g8tK"),
    (list) => list.writeUInt16LE(3, 4),
    (list) => list.writeUInt16LE(32, 6),
    (list) => list.writeUInt32LE(0, 8),
    (list) => list.writeUInt32LE(3, 8),
    (list) => list.writeUInt32LE(0xffffffff, 8),
  ]) refused(dmgImage("x", { payload }), format);
});
