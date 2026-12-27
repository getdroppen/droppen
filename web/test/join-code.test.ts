// Join codes' bytes (`lib/e2e/join-code.ts`): what both ends make out of the
// secret, pinned to the hub's own test vectors, and the link that carries it.
import assert from "node:assert/strict";
import { test } from "node:test";
import { formatJoinCode, forgetJoinCode, fromHex, generateJoinCode, hex, joinPairingCode, joinToken, parseJoinCode } from "../src/lib/e2e/index.js";

const VECTORS = [
  ["000102030405060708090a0b0c0d0e0f", "90216dc25ce5e779e8dc40d648a43cab", "45457673"],
  // Past 2^53, where a `Number` would come to other digits; and led by zeros.
  ["00000000000000000000000000000031", "74cd22e8f23be40a2cee89c6fdef4562", "00144028"],
  ["ffffffffffffffffffffffffffffffff", "ab2b3d305172651666f246c9e5289cdf", "59995319"],
] as const;

test("the hub's token and the pairing code, from the secret, as the hub's own vectors have them", async () => {
  for (const [secret, token, code] of VECTORS) {
    assert.equal(await joinToken({ secret: fromHex(secret) }), token, `the token of ${secret}`);
    assert.equal(await joinPairingCode({ secret: fromHex(secret) }), code, `the pairing code of ${secret}`);
  }
});

test("the pairing code is not one the token gives: the hub has that", async () => {
  const secret = fromHex(VECTORS[0][0]);
  assert.notEqual(await joinPairingCode({ secret: fromHex(await joinToken({ secret })) }), await joinPairingCode({ secret }));
});

test("a code goes into the link and comes back the same; each has a secret of its own", () => {
  const fingerprint = fromHex("0f1e2d3c4b5a69788796a5b4c3d2e1f0");
  const code = generateJoinCode(fingerprint);
  assert.notEqual(hex(code.secret), hex(generateJoinCode(fingerprint).secret));
  const text = formatJoinCode(code);
  assert.match(text, /^J1-[A-Z2-7]{26}-[A-Z2-7]{26}$/, "letters and digits a QR code and a URL take as they are");
  for (const read of [text, `#${text}`, text.toLowerCase(), ` ${text}\n`]) assert.deepEqual(parseJoinCode(read), code, read);
});

test("a link cut short, or none of ours, is no code", () => {
  const text = formatJoinCode(generateJoinCode(new Uint8Array(16)));
  for (const bad of ["", "#", text.slice(0, -1), text.slice(0, 40), `${text}A`, text.replace("J1-", "J2-"), `${text}-AA`, "RH1-AAAA-BBBB", "J1--", text.replace(/.$/, "1")]) {
    assert.equal(parseJoinCode(bad), null, bad);
  }
});

test("a code that is over keeps no secret", () => {
  const code = generateJoinCode(new Uint8Array(16));
  forgetJoinCode(code);
  assert.equal(hex(code.secret), "00".repeat(16));
});
