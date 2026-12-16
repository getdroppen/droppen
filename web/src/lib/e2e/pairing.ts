/*
 * Adding a second device (`droppen-proto/src/pairing.rs` has the why):
 *
 * - QR / pasted text: the new device's {@link Offer} — account, its id, its
 *   two public keys and a one-time secret `s` — as `RHP1-<base32>` (`DRP1-`
 *   is read too);
 * - numeric code: CPace (`pake.ts`); {@link PakeHello} from the existing
 *   device, {@link PakeAnswer} (with the new device's keys, under the
 *   responder's confirmation key) from the new one;
 * - either way the existing device signs "add device" and mails a
 *   {@link Delivery}: every `UK` epoch sealed to the new device, MAC'd with `s`
 *   (or the run's pairing secret). The new device opens it only against a
 *   verified chain that lists both of them ({@link openDelivery}).
 *
 * A new device whose browser lost another device's keys may say which one it
 * takes the place of, in its own words: in a v2 offer (`replaces` after the
 * v1 fields; one that names none is v1, byte for byte), or after a code run's
 * answer in a {@link Claim} MAC'd with the run's pairing secret.
 */
import { type Bytes, base32, concat, copy, DecodeError, equal, fromBase32, Reader, utf8, Writer } from "./bytes";
import { type ChainState, MAX_ID_LEN } from "./chain";
import { fingerprint } from "./keys";
import type { NoiseKeyPair } from "./noise";
import type { PakeKeys } from "./pake";
import { openFrom, pairingTag, requireCommitted, type SealContext, sealTo, verifyPairingTag } from "./wrap";

/** What {@link offerText} writes. */
export const OFFER_PREFIX = "RHP1-";
/** What {@link offerFromText} reads, in any case: {@link OFFER_PREFIX} and the newer `DRP1-`. */
export const OFFER_PREFIXES: readonly string[] = [OFFER_PREFIX, "DRP1-"];
/** An {@link Offer} that names no device it replaces. */
const OFFER_V1 = 1;
/** An {@link Offer} with `replaces` after the v1 fields: the newest this page reads. */
const OFFER_V2 = 2;
/** A {@link Delivery}'s version: its own, apart from the offer's. */
const DELIVERY_VERSION = 1;
/** A {@link Claim}'s version. */
const CLAIM_VERSION = 1;
const CI_LABEL = utf8("rh/v1 pair-ci\0");
const ANSWER_LABEL = utf8("rh/v1 pake answer\0");
const DELIVERY = utf8("delivery");
const REPLACES = utf8("replaces");
export const MAX_KEYS = 256;
/**
 * The longest device id an offer or a claim may say it replaces: the hub's
 * ids are 18 bytes, and 21 is the most that keeps a v2 offer of such ids at
 * QR version 9-M, as v1 offers are (`droppen-proto` `pairing::MAX_REPLACES_LEN`).
 */
export const MAX_REPLACES_LEN = 21;

export class PairingError extends Error {
  constructor(
    /**
     * `newerOffer`: a pairing code of a version past the newest this page reads (a reload reads it).
     * `badReplaces`: a `replaces` to write that no reader takes ({@link MAX_REPLACES_LEN}).
     */
    readonly kind: "badOffer" | "newerOffer" | "badTag" | "wrongAccount" | "fingerprint" | "sender" | "notListed" | "badAnswer" | "badClaim" | "badReplaces",
    message: string,
  ) {
    super(message);
    this.name = "PairingError";
  }
}

export interface Offer {
  account: string;
  device: string;
  signKey: Bytes;
  dhKey: Bytes;
  secret: Bytes;
  /** The device it says it takes the place of (its browser lost that one's keys): set, a v2 offer; absent, a v1 one. */
  replaces?: string;
}

/**
 * v1: `u8 1 ‖ str16 account ‖ str16 device ‖ 32 sign ‖ 32 dh ‖ 32 secret`; v2: `2` first and `str16 replaces` last.
 * A `replaces` no reader takes is a `badReplaces`, and nothing is written.
 */
export function encodeOffer(o: Offer): Bytes {
  if (o.replaces !== undefined) replacesToWrite(o.replaces);
  const w = new Writer().u8(o.replaces === undefined ? OFFER_V1 : OFFER_V2).str16(o.account).str16(o.device).raw(o.signKey).raw(o.dhKey).raw(o.secret);
  if (o.replaces !== undefined) w.str16(o.replaces);
  return w.finish();
}

export function offerText(o: Offer): string {
  return OFFER_PREFIX + base32(encodeOffer(o));
}

/**
 * {@link offerText}'s text, whitespace anywhere and any case, with any of
 * {@link OFFER_PREFIXES}: v1 or v2, and nothing after the last field. A
 * version past v2 is a `newerOffer`, not a `badOffer`: the code is fine, this
 * page is older than the device that showed it.
 */
export function offerFromText(text: string): Offer {
  const t = text.replace(/\s+/g, "");
  const prefix = OFFER_PREFIXES.find((p) => t.slice(0, p.length).toUpperCase() === p);
  const body = prefix === undefined ? null : fromBase32(t.slice(prefix.length));
  if (!body) throw new PairingError("badOffer", "not a pairing code");
  try {
    const r = new Reader(body);
    const version = r.u8();
    if (version > OFFER_V2) throw new PairingError("newerOffer", "a pairing code of a newer Droppen than this page");
    if (version !== OFFER_V1 && version !== OFFER_V2) throw new PairingError("badOffer", "not a pairing code");
    const offer: Offer = { account: r.str16("account id", MAX_ID_LEN), device: r.str16("device id", MAX_ID_LEN), signKey: r.bytes(32), dhKey: r.bytes(32), secret: r.bytes(32) };
    if (version === OFFER_V2) offer.replaces = readReplaces(r);
    r.finish();
    return offer;
  } catch (error) {
    if (error instanceof PairingError) throw error;
    throw new PairingError("badOffer", "not a pairing code");
  }
}

/**
 * Whether `id` may be named as replaced, in an offer or a claim: a device id
 * of 1 to {@link MAX_REPLACES_LEN} printable ASCII bytes, as the chain's ids
 * are. What is read and what is written both hold to it.
 */
function validReplaces(id: string): boolean {
  return id.length <= MAX_REPLACES_LEN && /^[\x21-\x7e]+$/.test(id);
}

function readReplaces(r: Reader): string {
  const id = r.str16("replaced device id", MAX_REPLACES_LEN);
  if (!validReplaces(id)) throw new DecodeError("invalid replaced device id");
  return id;
}

/** `id`, to write as a `replaces`: a `badReplaces` if no reader would take it. */
function replacesToWrite(id: string): string {
  if (!validReplaces(id)) throw new PairingError("badReplaces", `a replaced device id is 1 to ${MAX_REPLACES_LEN} printable ASCII characters`);
  return id;
}

/** The CPace channel identifier for pairing `device` into `account`. */
export function channelId(account: string, device: string): Bytes {
  return concat(CI_LABEL, utf8(account), Uint8Array.of(0), utf8(device));
}

export interface PakeHello {
  sid: Bytes;
  share: Bytes;
}

export function encodePakeHello(h: PakeHello): Bytes {
  return concat(h.sid, h.share);
}

export function decodePakeHello(data: Uint8Array): PakeHello {
  const r = new Reader(data);
  const h = { sid: r.bytes(16), share: r.bytes(32) };
  r.finish();
  return h;
}

export interface PakeAnswer {
  share: Bytes;
  device: string;
  signKey: Bytes;
  dhKey: Bytes;
  tag: Bytes;
}

function answerBody(hello: PakeHello, share: Uint8Array, device: string, signKey: Uint8Array, dhKey: Uint8Array): Bytes {
  return new Writer().raw(ANSWER_LABEL).raw(hello.sid).raw(hello.share).raw(share).str16(device).raw(signKey).raw(dhKey).finish();
}

async function hmac(key: Uint8Array, data: Uint8Array): Promise<Bytes> {
  const k = await crypto.subtle.importKey("raw", copy(key), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return new Uint8Array(await crypto.subtle.sign("HMAC", k, copy(data)));
}

/** The new device's answer to `hello` after finishing its run. */
export async function pakeAnswer(hello: PakeHello, share: Uint8Array, device: string, signKey: Uint8Array, dhKey: Uint8Array, keys: PakeKeys): Promise<PakeAnswer> {
  return { share: copy(share), device, signKey: copy(signKey), dhKey: copy(dhKey), tag: await hmac(keys.confirmResponder, answerBody(hello, share, device, signKey, dhKey)) };
}

/** The existing device's check that the same code made the answer. */
export async function verifyPakeAnswer(answer: PakeAnswer, hello: PakeHello, keys: PakeKeys): Promise<void> {
  const want = await hmac(keys.confirmResponder, answerBody(hello, answer.share, answer.device, answer.signKey, answer.dhKey));
  if (!equal(want, answer.tag)) throw new PairingError("badAnswer", "the answer was not made with the same code");
}

export function encodePakeAnswer(a: PakeAnswer): Bytes {
  return new Writer().raw(a.share).str16(a.device).raw(a.signKey).raw(a.dhKey).raw(a.tag).finish();
}

export function decodePakeAnswer(data: Uint8Array): PakeAnswer {
  const r = new Reader(data);
  const a = { share: r.bytes(32), device: r.str16("device id", MAX_ID_LEN), signKey: r.bytes(32), dhKey: r.bytes(32), tag: r.bytes(32) };
  r.finish();
  return a;
}

/**
 * The numeric run's claim (new device → existing device, posted after its
 * answer): the device it takes the place of, MAC'd with the run's pairing
 * secret under its own label, so neither a delivery's MAC nor anything the
 * hub makes passes for one. `u8 1 ‖ str16 replaces ‖ 32 tag`.
 */
export interface Claim {
  replaces: string;
  tag: Bytes;
}

/** A `replaces` no reader takes is a `badReplaces`: nothing is written or MAC'd. */
function claimBody(replaces: string): Bytes {
  return new Writer().u8(CLAIM_VERSION).str16(replacesToWrite(replaces)).finish();
}

/** The new device's claim that it replaces `replaces`, MAC'd with the run's `pairSecret`. */
export async function createClaim(replaces: string, pairSecret: Uint8Array): Promise<Claim> {
  return { replaces, tag: await pairingTag(pairSecret, [REPLACES, claimBody(replaces)]) };
}

export function encodeClaim(c: Claim): Bytes {
  return concat(claimBody(c.replaces), c.tag);
}

export function decodeClaim(data: Uint8Array): Claim {
  const r = new Reader(data);
  if (r.u8() !== CLAIM_VERSION) throw new DecodeError("pairing claim version");
  const claim = { replaces: readReplaces(r), tag: r.bytes(32) };
  r.finish();
  return claim;
}

/** The existing device's check: whoever made it knew the run's `pairSecret`. */
export async function checkClaimTag(c: Claim, pairSecret: Uint8Array): Promise<void> {
  if (!(await verifyPairingTag(pairSecret, [REPLACES, claimBody(c.replaces)], c.tag))) throw new PairingError("badClaim", "the claim was not made by the device that answered the code");
}

export interface Delivery {
  account: string;
  fingerprint: Bytes;
  sender: string;
  senderSign: Bytes;
  senderDh: Bytes;
  keys: { epoch: number; sealed: Bytes }[];
  tag: Bytes;
}

function deliveryBody(d: Omit<Delivery, "tag">): Bytes {
  if (d.keys.length > MAX_KEYS) throw new DecodeError("too many delivered keys");
  const w = new Writer().u8(DELIVERY_VERSION).str16(d.account).raw(d.fingerprint).str16(d.sender).raw(d.senderSign).raw(d.senderDh).u16(d.keys.length);
  for (const k of d.keys) w.u32(k.epoch).u16(k.sealed.length).raw(k.sealed);
  return w.finish();
}

/**
 * Seal every `UK` epoch in `userKeys` from `sender` (a full device of `chain`,
 * with Noise key pair `senderDh`) to `recipient`, and MAC it with `secret`.
 * `opts` fixes randomness for test vectors only.
 */
export async function createDelivery(
  chain: ChainState,
  sender: string,
  senderSign: Uint8Array,
  senderDh: NoiseKeyPair,
  recipient: string,
  recipientDh: Uint8Array,
  userKeys: { epoch: number; key: Uint8Array }[],
  secret: Uint8Array,
): Promise<Delivery> {
  const keys = [];
  for (const { epoch, key } of userKeys) {
    const ctx: SealContext = { purpose: "userKey", account: chain.account, sender, recipient, epoch };
    keys.push({ epoch, sealed: await sealTo(senderDh, recipientDh, ctx, key) });
  }
  const body = { account: chain.account, fingerprint: await fingerprint(chain.accountKey), sender, senderSign: copy(senderSign), senderDh: copy(senderDh.publicKey), keys };
  return { ...body, tag: await pairingTag(secret, [DELIVERY, deliveryBody(body)]) };
}

export function encodeDelivery(d: Delivery): Bytes {
  return concat(deliveryBody(d), d.tag);
}

export function decodeDelivery(data: Uint8Array): Delivery {
  const r = new Reader(data);
  if (r.u8() !== DELIVERY_VERSION) throw new DecodeError("pairing delivery version");
  const account = r.str16("account id", MAX_ID_LEN);
  const fp = r.bytes(16);
  const sender = r.str16("device id", MAX_ID_LEN);
  const senderSign = r.bytes(32);
  const senderDh = r.bytes(32);
  const count = r.u16();
  if (count > MAX_KEYS) throw new DecodeError("too many delivered keys");
  const keys = [];
  for (let i = 0; i < count; i++) {
    const epoch = r.u32();
    keys.push({ epoch, sealed: r.bytes(r.u16()) });
  }
  const tag = r.bytes(32);
  r.finish();
  return { account, fingerprint: fp, sender, senderSign, senderDh, keys, tag };
}

/** The MAC alone: whoever made it knew `secret`. */
export async function checkDeliveryTag(d: Delivery, secret: Uint8Array): Promise<void> {
  if (!(await verifyPairingTag(secret, [DELIVERY, deliveryBody(d)], d.tag))) throw new PairingError("badTag", "the delivery was not made by whoever saw this device's code");
}

/**
 * What the new device checks before it says "paired", and the `UK` epochs it
 * was handed (raw, to be wrapped at once by the caller): the MAC, then the
 * verified `chain` (account, the account key's fingerprint, a current full
 * sender with the delivery's keys, this device listed with its own keys),
 * then each sealed key, which must be the one the chain committed for its
 * epoch (a `WrapError` of kind `uncommitted` if not).
 */
export async function openDelivery(d: Delivery, secret: Uint8Array, chain: ChainState, me: string, meSign: Uint8Array, meDh: NoiseKeyPair): Promise<{ epoch: number; key: Bytes }[]> {
  await checkDeliveryTag(d, secret);
  if (chain.account !== d.account) throw new PairingError("wrongAccount", "the delivery is for another account than the chain the hub serves");
  if (!equal(await fingerprint(chain.accountKey), d.fingerprint)) throw new PairingError("fingerprint", "the account key does not have the fingerprint the delivery names");
  const sender = chain.admin(d.sender);
  if (!sender || !equal(sender.info.signKey, d.senderSign) || !equal(sender.info.dhKey, d.senderDh)) {
    throw new PairingError("sender", "the sender is not a current admin (full) device with the keys the delivery names");
  }
  const mine = chain.device(me);
  if (!mine || !equal(mine.info.signKey, meSign) || !equal(mine.info.dhKey, meDh.publicKey)) throw new PairingError("notListed", "the chain does not list this device with its own keys (yet)");
  const out = [];
  for (const { epoch, sealed } of d.keys) {
    const ctx: SealContext = { purpose: "userKey", account: d.account, sender: d.sender, recipient: me, epoch };
    // Exactly the key the chain committed for the epoch (else WrapError "uncommitted").
    const key = await requireCommitted(await openFrom(meDh, d.senderDh, ctx, sealed), (k) => chain.checkUserKey(epoch, k));
    out.push({ epoch, key });
  }
  return out;
}
