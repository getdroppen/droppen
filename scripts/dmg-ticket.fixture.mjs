// A signed and stapled disk image for tests (dmg-ticket.test.mjs,
// publish-release.test.mjs), laid out as codesign and stapler leave one.

import { createHash } from "node:crypto";

const sha256 = (data) => createHash("sha256").update(data).digest();
const blob = (magic, body) => {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(magic, 0);
  head.writeUInt32BE(8 + body.length, 4);
  return Buffer.concat([head, body]);
};
const u32 = (value) => {
  const bytes = Buffer.alloc(4);
  bytes.writeUInt32LE(value);
  return bytes;
};

/**
 * A disk image holding `data`: the data, a signature (code directory,
 * certificate signature, ticket) and the trailer. `without` leaves one of the
 * three blobs out; `ticketFor` staples the ticket of another code directory.
 * `directory`, `ticket` and `payload` each get their bytes to change in
 * place before anything is made from them; `between` goes between the
 * signature and the trailer.
 */
export function dmgImage(data, { without = "", ticketFor = null, directory = () => {}, payload = () => {}, ticket = () => {}, between = "" } = {}) {
  const bytes = Buffer.from(data);
  const trailer = Buffer.alloc(512);
  trailer.write("koly", 0);
  trailer.writeBigUInt64BE(BigInt(bytes.length), 296);

  // Six special hashes, the sixth of the trailer, then the data's.
  const HASHES = 44 + 6 * 32;
  const cd = blob(0xfade0c02, Buffer.alloc(HASHES + 32 - 8));
  cd.writeUInt32BE(HASHES, 16);
  cd.writeUInt32BE(6, 24);
  cd.writeUInt32BE(1, 28);
  cd.writeUInt32BE(bytes.length, 32);
  cd[36] = 32;
  cd[37] = 2; // SHA-256
  sha256(trailer).copy(cd, HASHES - 6 * 32);
  sha256(bytes).copy(cd, HASHES);
  directory(cd);

  // Two records: another program's, and this image's.
  const list = Buffer.concat([
    Buffer.from("g8tk\x02\x00\x14\x00", "latin1"), u32(2), Buffer.alloc(12),
    Buffer.from([2]), sha256("another program").subarray(0, 20),
    Buffer.from([2]), ticketFor ?? sha256(cd).subarray(0, 20),
  ]);
  payload(list);
  const certificates = Buffer.from("Apple's certificates");
  const stapled = Buffer.concat([Buffer.from("s8ch"), u32(1), u32(certificates.length), u32(list.length), certificates, list, Buffer.from("Apple's signature")]);
  ticket(stapled);

  const blobs = [
    ["directory", 0, cd],
    ["certificate", 0x10000, blob(0xfade0b01, Buffer.from("a certificate's signature"))],
    ["ticket", 0x10002, blob(0xfade0b01, stapled)],
  ].filter(([name]) => name !== without);
  const index = Buffer.alloc(12 + blobs.length * 8);
  let at = index.length;
  blobs.forEach(([, slot, body], i) => {
    index.writeUInt32BE(slot, 12 + i * 8);
    index.writeUInt32BE(at, 16 + i * 8);
    at += body.length;
  });
  index.writeUInt32BE(0xfade0cc0, 0);
  index.writeUInt32BE(at, 4);
  index.writeUInt32BE(blobs.length, 8);
  trailer.writeBigUInt64BE(BigInt(at), 304);
  return Buffer.concat([bytes, index, ...blobs.map(([, , body]) => body), Buffer.from(between), trailer]);
}
