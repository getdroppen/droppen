// Pairing a second device (`lib/hub/pairing.ts`), both ends against a fake hub.
//
// What these pin: the QR / pasted text parses back into exactly the offered
// keys (and is refused for another account, or a device already in the
// chain); the existing device signs "add device" for those keys and mails a
// delivery the new device accepts only with its secret, against a chain that
// verifies and lists it — "paired" only then, with the account's user keys;
// a numeric code runs CPace once (a second hello is ignored), a wrong code
// aborts on both ends, and a code is never reused; only the new device closes
// its pairing; a device already in the chain that lacks its keys pairs again
// (a new secret, no second add), and one that never pinned the account takes
// no mailed keys at all. A new device may name the device it replaces — in a
// v2 offer, or in a claim after a code run's answer that checks with the
// run's secret — and the candidate carries it: a claim that came with the
// answer at once, one that came while the fingerprints were compared when the
// run's candidate is taken, and none after; the delivery never waits for it,
// and looking for it ends at its deadline or with the run, requests and
// pauses alike. A code of a newer version than this page reads is said to be
// one, scanned or pasted.
import assert from "node:assert/strict";
import test from "node:test";
import {
  type Bytes,
  Cpace,
  channelId,
  concat,
  createClaim,
  createDelivery,
  decodeClaim,
  decodePakeHello,
  encodeClaim,
  encodeDelivery,
  encodeOffer,
  encodePakeAnswer,
  fromHex,
  hex,
  MAX_REPLACES_LEN,
  offerFromText,
  offerText,
  OFFER_PREFIX,
  PairingError,
  type PakeHello,
  pairingTag,
  pakeAnswer,
  utf8,
  base32,
} from "../src/lib/e2e/index.js";
import { scannedOffer } from "../src/features/cloud/add-device.js";
import { errorText } from "../src/features/cloud/ui.js";
import type { CloudAccount } from "../src/lib/hub/account.js";
import { HubApiError, MAIL_PAIRING } from "../src/lib/hub/api.js";
import {
  abandonCandidate,
  candidateFromOffer,
  completePairing,
  type CompleteDeps,
  PairingResponder,
  type ResponderDeps,
  type ResponderState,
  CodeRun,
  type InitiatorDeps,
  runCodeInitiator,
} from "../src/lib/hub/pairing.js";
import { createV2Genesis, FakeKeysHub, RecordingKeyStore } from "./fake-keys-hub.js";

const made: PairingResponder[] = [];
/** What each test runs by hand on the new device's side (`answerByHand`), stopped when it ends. */
const hands: AbortController[] = [];
test.afterEach(() => {
  for (const r of made.splice(0)) r.stop();
  for (const h of hands.splice(0)) h.abort();
});

function responderFor(b: CloudAccount, extra: Partial<ResponderDeps> = {}): PairingResponder {
  return remember(new PairingResponder({
    ...extra,
    api: b.api,
    token: b.session.token,
    account: b.account,
    device: b.deviceId,
    signPublic: b.keys.signPublic,
    noise: b.noiseKeys,
    chain: async () => {
      await b.sync();
      return b.chain;
    },
    storeUserKeys: (keys) => b.storeUserKeys(keys),
    pollMs: 1,
    chainRetries: 1,
  }));
}

function remember(r: PairingResponder): PairingResponder {
  made.push(r);
  return r;
}

function completeDeps(a: CloudAccount): CompleteDeps {
  return {
    api: a.api,
    token: a.session.token,
    device: a.deviceId,
    signPublic: a.keys.signPublic,
    noise: a.noiseKeys,
    chain: () => a.chain!,
    append: (action) => a.append(action),
    withUserKeys: (use) => a.withUserKeys(use),
  };
}

/** Run the responder's rounds by hand until `done` (no timers). */
async function until(r: PairingResponder, done: (s: ResponderState) => boolean, rounds = 20): Promise<ResponderState> {
  for (let i = 0; i < rounds && !done(r.state); i++) await r.tick();
  return r.state;
}

/** Wait for the responder's fire-and-forget hub write (a close) to land. */
async function settles(check: () => boolean, ms = 2_000): Promise<void> {
  const end = Date.now() + ms;
  while (!check() && Date.now() < end) await new Promise((resolve) => setTimeout(resolve, 2));
}

async function twoDevices() {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a); // MK epoch 0, committed, its blob in the keyring
  const b = await hub.device("tok");
  assert.equal(b.standing, "absent", "signed in and registered, not in the chain");
  return { hub, a, b };
}

test("QR: the offer's text parses back to the same keys, and only for this account", async () => {
  const { a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  r.stop();
  assert.match(text, /^RHP1-[A-Z2-7]+$/);
  const offer = offerFromText(text.toLowerCase().replace(/(.{8})/g, "$1 "));
  assert.equal(offer.device, b.deviceId);
  assert.equal(hex(offer.signKey), hex(b.keys.signPublic));
  assert.equal(hex(offer.dhKey), hex(b.keys.dhPublic));
  const c = await candidateFromOffer(text, a.chain!);
  assert.equal(c.device, b.deviceId);
  assert.match(c.fingerprint, /^[A-Z2-7]{4}(-[A-Z2-7]{4}){3}$/);
  assert.equal(r.state.kind, "offer");
  assert.equal((r.state as { fingerprint: string }).fingerprint, c.fingerprint, "both screens show the same fingerprint");
  // The same offer with the newer DRP1- prefix, any case, pasted with spaces: the same candidate.
  const dr = text.replace(/^RHP1-/, "DRP1-");
  assert.deepEqual(offerFromText(dr.toLowerCase().replace(/(.{8})/g, "$1 ")), offer);
  const fromDr = await candidateFromOffer(dr, a.chain!);
  assert.deepEqual(fromDr, c);
  assert.equal(c.replaces, null, "a v1 offer names no device it replaces");
  for (const other of ["RH1-", "DR1-", "RHR1-", "DRR1-", "DRP2-"]) {
    await assert.rejects(candidateFromOffer(text.replace(/^RHP1-/, other), a.chain!), { name: "PairingError" }, other);
  }

  await assert.rejects(candidateFromOffer("RHP1-AAAA", a.chain!), { name: "PairingError" });
  await assert.rejects(candidateFromOffer("DRP1-AAAA", a.chain!), { name: "PairingError" });
  await assert.rejects(candidateFromOffer("hello", a.chain!), { name: "PairingError" });
  const other = offerText({ ...offer, account: "a-other" });
  await assert.rejects(candidateFromOffer(other, a.chain!), (e: unknown) => e instanceof PairingError && e.kind === "wrongAccount");
  const self = offerText({ ...offer, device: a.deviceId });
  await assert.rejects(candidateFromOffer(self, a.chain!), (e: unknown) => e instanceof PairingError && e.kind === "badOffer");
});

test("QR: add device, deliver every user key, and the new device is paired only once the chain lists it", async () => {
  const { hub, a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  r.stop(); // drive it by hand
  const c = await candidateFromOffer(text, a.chain!);
  await completePairing(completeDeps(a), c);
  const last = a.chain!.suffix(1)[0]!.draft.action;
  assert.equal(last.type, "addDevice");
  assert.ok(last.type === "addDevice" && last.device.id === b.deviceId && last.device.full && hex(last.device.dhKey) === hex(b.keys.dhPublic));
  const mail = hub.mail.filter((m) => m.recipient === b.deviceId);
  assert.deepEqual(mail.map((m) => [m.purpose, m.epoch, m.sender]), [[MAIL_PAIRING, 0, a.deviceId]]);

  const fresh = responderFor(b);
  (fresh as unknown as { secrets: Uint8Array[] }).secrets = (r as unknown as { secrets: Uint8Array[] }).secrets;
  // `stop()` zeroed the first responder's secret: a fresh run must not accept it.
  const state = await until(fresh, (s) => s.kind === "paired" || s.kind === "failed", 3);
  assert.equal(state.kind, "idle", "a delivery its secret does not check is dropped, not trusted");
  assert.equal(hub.mail.filter((m) => m.recipient === b.deviceId).length, 0, "and acked");
});

test("QR end to end: paired, the user keys open the machine's keyring blobs, the mail is acked", async () => {
  const { hub, a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  const running = r as unknown as { stopped: boolean };
  running.stopped = true; // no timer loop; ticks by hand
  running.stopped = false;
  const c = await candidateFromOffer(text, a.chain!);
  await completePairing(completeDeps(a), c);
  const state = await until(r, (s) => s.kind === "paired" || s.kind === "failed");
  r.stop();
  assert.deepEqual(state, { kind: "paired", epochs: [0] });
  assert.equal(b.standing, "active");
  assert.deepEqual(await b.vault.epochs(), [0]);
  await b.keyring.refresh();
  const keys = await b.machineKeys("m-1");
  const mine = await a.machineKeys("m-1");
  assert.deepEqual([...keys.keys()], [0]);
  const { indexStream } = await import("../src/lib/e2e/index.js");
  assert.equal(hex(await indexStream(keys.get(0)!)), hex(await indexStream(mine.get(0)!)), "the same MK on both devices");
  assert.equal(hub.mail.filter((m) => m.recipient === b.deviceId).length, 0);
});

test("a delivery MAC'd correctly but for a chain that does not list the new device is refused", async () => {
  const { hub, a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  const offer = offerFromText(text);
  // Someone who saw the code mails a delivery but never signs "add device".
  const d = await a.vault.withAllRaw((keys) => createDelivery(a.chain!, a.deviceId, a.keys.signPublic, a.noiseKeys, b.deviceId, b.keys.dhPublic, keys, offer.secret));
  await a.api.mail(a.session.token, { recipient: b.deviceId, sender: a.deviceId, purpose: MAIL_PAIRING, epoch: 0, sealed: encodeDelivery(d) });
  const state = await until(r, (s) => s.kind === "paired" || s.kind === "failed");
  r.stop();
  assert.equal(state.kind, "failed");
  assert.equal((state as { reason: string }).reason, "badDelivery");
  assert.deepEqual(await b.vault.epochs(), [], "no key kept");
  assert.equal(hub.mail.filter((m) => m.recipient === b.deviceId).length, 0);
});

test("numeric code: one CPace run, the answer checked, paired", async () => {
  const { hub, a, b } = await twoDevices();
  const r = responderFor(b);
  const code = await r.startCode();
  assert.match(code, /^\d{8}$/);
  // One code per screen: asking again (back from the QR tab) shows the same one, and opens nothing.
  assert.equal(await r.startCode(), code, "one code per screen");
  assert.equal(hub.pairings.size, 1);
  const [pairing] = await a.api.pairings(a.session.token);
  assert.equal(pairing!.device, b.deviceId);
  // The initiator posts its hello and polls for the answer; the responder answers in between.
  const answering = (async () => {
    await until(r, (s) => s.kind === "answered" || s.kind === "failed");
  })();
  const c = await runCodeInitiator({ api: a.api, token: a.session.token, account: a.account, pollMs: 1 }, pairing!, code);
  await answering;
  assert.equal(c.device, b.deviceId);
  assert.equal(hex(c.dhKey), hex(b.keys.dhPublic));
  assert.equal(hub.pairings.size, 1, "the initiator leaves the pairing to the device that opened it");
  await completePairing(completeDeps(a), c);
  const state = await until(r, (s) => s.kind === "paired" || s.kind === "failed");
  r.stop();
  assert.deepEqual(state, { kind: "paired", epochs: [0] });
  assert.equal(b.standing, "active");
  assert.ok(b.pinned, "the delivery vouched for the account");
  assert.equal(hub.pairings.size, 0, "the new device closed its pairing once its delivery arrived");
});

test("numeric code: a wrong code aborts on both ends, and the code is spent", async () => {
  const { hub, a, b } = await twoDevices();
  let clock = Date.now();
  const r = responderFor(b, { now: () => clock });
  const code = await r.startCode();
  const wrong = String((Number(code) + 1) % 100_000_000).padStart(8, "0");
  const [pairing] = await a.api.pairings(a.session.token);
  const answering = until(r, (s) => s.kind === "answered" || s.kind === "failed");
  await assert.rejects(
    runCodeInitiator({ api: a.api, token: a.session.token, account: a.account, pollMs: 1 }, pairing!, wrong),
    (e: unknown) => e instanceof PairingError && e.kind === "badAnswer",
  );
  await answering;
  assert.equal(hub.pairings.size, 1, "the initiator does not close it");
  assert.equal((await until(r, (s) => s.kind === "failed", 3)).kind, "answered", "the new device waits for a delivery that never comes…");
  clock += 10 * 60 * 1000 + 1;
  const state = await until(r, (s) => s.kind === "failed");
  assert.equal(state.kind, "failed");
  assert.equal((state as { reason: string }).reason, "codeFailed");
  await settles(() => hub.pairings.size === 0);
  assert.equal(hub.pairings.size, 0, "…then gives up and closes it");
  assert.equal(a.chain!.deviceRecord(b.deviceId), undefined, "nothing signed");
  assert.equal(hub.mail.filter((m) => m.recipient === b.deviceId).length, 0);
  // Start again: a new responder, a new code, a new pairing.
  const again = responderFor(b);
  const next = await again.startCode();
  again.stop();
  assert.notEqual(next, code);
});

test("numeric code: the new device answers only the first hello (one run per code)", async () => {
  const { hub, a, b } = await twoDevices();
  const r = responderFor(b);
  const code = await r.startCode();
  const [pairing] = await a.api.pairings(a.session.token);
  const { Cpace, channelId, encodePakeHello, newSid, utf8 } = await import("../src/lib/e2e/index.js");
  for (const guess of ["00000000", code]) {
    const run = await Cpace.start("initiator", utf8(guess), channelId(a.account, b.deviceId), newSid());
    await a.api.postPairingMessage(a.session.token, pairing!.id, "initiator", encodePakeHello({ sid: newSid(), share: run.share }));
  }
  await until(r, (s) => s.kind === "answered" || s.kind === "failed");
  r.stop();
  const answers = hub.pairings.get(pairing!.id)?.messages.filter((m) => m.from === "responder") ?? [];
  assert.ok(answers.length <= 1, "at most one answer for one code");
});

test("a code answered but never confirmed: the new device gives up and closes the pairing", async () => {
  const { hub, a, b } = await twoDevices();
  let clock = Date.now();
  const r = responderFor(b, { now: () => clock });
  const code = await r.startCode();
  const [pairing] = await a.api.pairings(a.session.token);
  const answering = until(r, (s) => s.kind === "answered");
  const c = await runCodeInitiator({ api: a.api, token: a.session.token, account: a.account, pollMs: 1 }, pairing!, code);
  await answering;
  abandonCandidate(c);
  assert.ok(c.secret.every((x) => x === 0), "its secret forgotten");
  // Another device outside the chain cannot close it (its opener, or any
  // current full device, can: M2 re-review).
  const other = await hub.device("tok", new RecordingKeyStore());
  await other.api.closePairing(other.session.token, pairing!.id);
  assert.equal(hub.pairings.size, 1, "still open");
  clock += 10 * 60 * 1000 + 1;
  const state = await until(r, (s) => s.kind === "failed");
  assert.equal((state as { reason: string }).reason, "codeFailed");
  await settles(() => hub.pairings.size === 0);
  assert.equal(hub.pairings.size, 0);
});

test("the hub's push of the new entry landing before the append's answer does not break adding", async () => {
  const { hub, a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  // As the follower does: the hub pushes the entry to the page's chain subscription before it answers the POST.
  hub.afterAppend = async (entries) => {
    await a.absorb(entries.map((e) => fromHex(e)));
  };
  const c = await candidateFromOffer(text, a.chain!);
  await completePairing(completeDeps(a), c);
  hub.afterAppend = null;
  assert.equal(a.chain!.seq, hub.chain.length - 1);
  assert.equal(a.chain!.device(b.deviceId)?.admin, true);
  const state = await until(r, (s) => s.kind === "paired" || s.kind === "failed");
  assert.equal(state.kind, "paired");
});

test("an add whose delivery failed is retried by pairing again: the same keys, no second add, the new secret", async () => {
  const { hub, a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  const c = await candidateFromOffer(text, a.chain!);
  hub.failMail = 1;
  await assert.rejects(completePairing(completeDeps(a), c), { status: 503 }, "a delivery that did not go out is said so");
  const seq = hub.chain.length;
  assert.equal(a.chain!.device(b.deviceId)?.admin, true, "added all the same");
  assert.equal(hub.mail.filter((m) => m.recipient === b.deviceId).length, 0);

  // Its keys sent as ordinary mail are not taken: this browser never pinned the account.
  await a.resendUserKeys(b.deviceId);
  await b.sync();
  assert.equal(b.standing, "active");
  assert.equal(b.pinned, false);
  assert.equal(await b.receiveMail(), 0);
  assert.deepEqual(await b.vault.epochs(), [], "no mailed key taken by a device that never pinned the account");
  assert.equal(await b.lacksKeys(), true);

  // It pairs again: a new screen, a new secret. The existing device sees it
  // listed with these very keys, adds nothing, and delivers again.
  r.stop();
  const again = responderFor(b);
  const next = await candidateFromOffer(await again.startOffer(), a.chain!);
  assert.equal(await completePairing(completeDeps(a), next), "redelivered");
  assert.equal(hub.chain.length, seq, "no second add");
  assert.deepEqual(await until(again, (s) => s.kind === "paired" || s.kind === "failed"), { kind: "paired", epochs: [0] });
  assert.ok(b.pinned);
  assert.equal(await b.receiveMail(), 0, "pinned now, it takes the mail that waited (nothing new) and clears it");
  // The old screen's text is spent: its secret is gone with that screen.
  const stale = await candidateFromOffer(text, a.chain!);
  assert.equal(await completePairing(completeDeps(a), stale), "redelivered");
  assert.deepEqual(hub.mail.filter((m) => m.recipient === b.deviceId).map((m) => m.purpose), [MAIL_PAIRING], "left for a screen that is not there");

  // Another device's keys under that id do not pass.
  const offer = offerFromText(text);
  await assert.rejects(candidateFromOffer(offerText({ ...offer, dhKey: a.keys.dhPublic }), a.chain!), (e: unknown) => e instanceof PairingError && e.kind === "badOffer");
});

/** A device id the new device says it takes the place of. */
const OLD = "d-7654zyxwvutsrqpo";

test("QR: a v2 offer names the device it replaces; the candidate carries it, and pairing goes as before", async () => {
  const { a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  // The same screen's offer, as a newer new device writes it when its browser lost another device's keys.
  const v2 = offerText({ ...offerFromText(text), replaces: OLD });
  assert.ok(v2.startsWith(OFFER_PREFIX) && v2 !== text);
  const c = await candidateFromOffer(v2, a.chain!);
  assert.equal(c.device, b.deviceId);
  assert.equal(c.replaces, OLD);
  assert.equal(c.fingerprint, (await candidateFromOffer(text, a.chain!)).fingerprint, "the same keys, the same fingerprint");
  await completePairing(completeDeps(a), c);
  const state = await until(r, (s) => s.kind === "paired" || s.kind === "failed");
  r.stop();
  assert.deepEqual(state, { kind: "paired", epochs: [0] });
});

test("a code of a newer version than this page reads is said to be one, pasted or scanned", async () => {
  const { a, b } = await twoDevices();
  const r = responderFor(b);
  const text = await r.startOffer();
  r.stop();
  const bytes = encodeOffer({ ...offerFromText(text), replaces: OLD });
  const newer = OFFER_PREFIX + base32(Uint8Array.of(3, ...bytes.subarray(1)));
  const newerError = (e: unknown) => e instanceof PairingError && e.kind === "newerOffer";
  assert.throws(() => offerFromText(newer), newerError);
  assert.throws(() => offerFromText(newer.replace(/^RHP1-/, "drp1-")), newerError);
  await assert.rejects(candidateFromOffer(newer, a.chain!), newerError);
  // Pasted, or read by the camera: the camera stops at it rather than scanning past, and the page says to reload.
  assert.equal(scannedOffer(newer), true, "the camera stops at a newer code");
  const { default: i18n } = await import("./i18n-all.js");
  const said = errorText(offerError(newer));
  assert.equal(said, "this pairing code comes from a newer Droppen: reload this page, then read it again");
  await i18n.changeLanguage("zh-CN");
  try {
    assert.equal(errorText(offerError(newer)), "这个配对码来自更新版本的 Droppen：请刷新本页，再读一次");
  } finally {
    await i18n.changeLanguage("en");
  }
  // What this page reads stops the camera too; anything else it scans past, as before.
  assert.equal(scannedOffer(text), true);
  assert.equal(scannedOffer(offerText({ ...offerFromText(text), replaces: OLD })), true);
  for (const other of ["RHP1-AAAA", "hello", "https://example.com", OFFER_PREFIX + base32(Uint8Array.of(0, ...bytes.subarray(1)))]) {
    assert.equal(scannedOffer(other), false, other);
  }
  assert.notEqual(errorText(offerError("RHP1-AAAA")), said, "a code that is no code is not said to be newer");
});

function offerError(text: string): unknown {
  try {
    offerFromText(text);
  } catch (error) {
    return error;
  }
  return null;
}


/**
 * The new device's half of a code run by hand, as a newer one runs it: its
 * answer (`answered` told once it is posted), then — if `claim` makes one
 * from the run's pairing secret — that message, once `after` (when given)
 * resolves. Gives up after 5 s without a hello, and when the test ends.
 */
async function answerByHand(
  b: CloudAccount,
  pairing: string,
  code: string,
  opts: { claim?: (pairSecret: Bytes) => Promise<Uint8Array>; after?: Promise<unknown>; answered?: () => void } = {},
): Promise<void> {
  const hand = new AbortController();
  hands.push(hand);
  const deadline = Date.now() + 5_000;
  let hello: PakeHello | undefined;
  while (!hello) {
    hand.signal.throwIfAborted();
    if (Date.now() > deadline) throw new Error("no hello came");
    const m = (await b.api.pairingMessages(b.session.token, pairing, 0)).find((x) => x.from === "initiator");
    if (m) hello = decodePakeHello(m.body);
    else await new Promise((resolve) => setTimeout(resolve, 1));
  }
  const run = await Cpace.start("responder", utf8(code), channelId(b.account, b.deviceId), hello.sid);
  const keys = await run.finish(hello.share);
  const answer = await pakeAnswer(hello, run.share, b.deviceId, b.keys.signPublic, b.noiseKeys.publicKey, keys);
  await b.api.postPairingMessage(b.session.token, pairing, "responder", encodePakeAnswer(answer));
  opts.answered?.();
  if (!opts.claim) return;
  await opts.after;
  hand.signal.throwIfAborted();
  await b.api.postPairingMessage(b.session.token, pairing, "responder", await opts.claim(keys.pairSecret));
}

/** The claim that the new device replaces `replaces`, made with the run's pairing secret. */
const claimOf = (replaces: string) => async (pairSecret: Bytes) => encodeClaim(await createClaim(replaces, pairSecret));

/** A promise, and the call that resolves it: what a test lets happen, and when. */
function gate(): { open: () => void; opened: Promise<void> } {
  let open!: () => void;
  const opened = new Promise<void>((resolve) => (open = resolve));
  return { open, opened };
}

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** A pairing opened by `b`, as the full device `a` lists it. */
async function openedBy(a: CloudAccount, b: CloudAccount) {
  const id = await b.api.openPairing(b.session.token, b.deviceId);
  const pairing = (await a.api.pairings(a.session.token)).find((p) => p.id === id)!;
  return { id, pairing };
}

function initiatorDeps(a: CloudAccount, extra: Partial<InitiatorDeps> = {}): InitiatorDeps {
  return { api: a.api, token: a.session.token, account: a.account, pollMs: 1, ...extra };
}

/**
 * `a`'s pairing API, with `next` deciding each read of the messages once the
 * answer was read: `"hang"` (it never returns, whatever its signal says: the
 * signal is kept in `hung`), an error to throw, `"pass"` to the hub, or a
 * promise to pass to the hub once it resolves. A read before that waits for
 * `ready`, when given.
 */
function scriptedApi(a: CloudAccount, next: (read: number) => "hang" | "pass" | Error | Promise<unknown>, ready?: Promise<unknown>) {
  const hung: (AbortSignal | undefined)[] = [];
  const times: number[] = [];
  let answered = false;
  const api: InitiatorDeps["api"] = {
    postPairingMessage: a.api.postPairingMessage.bind(a.api),
    pairingMessages: async (token, id, after, signal) => {
      if (answered) {
        times.push(Date.now());
        const step = next(times.length);
        if (step === "hang") {
          hung.push(signal);
          return new Promise<never>(() => {});
        }
        if (step instanceof Promise) await step;
        else if (step !== "pass") throw step;
      } else await ready;
      const got = await a.api.pairingMessages(token, id, after, signal);
      answered ||= got.some((m) => m.from === "responder");
      return got;
    },
  };
  return { api, hung, times };
}

/**
 * Timers of a second or more set while `run` goes (the look's pauses and
 * deadline; the tests' own polls are shorter), and how many are still
 * pending once it is done.
 */
async function longTimersLeft(run: () => Promise<void>): Promise<{ set: number; left: number }> {
  const pending = new Set<unknown>();
  let set = 0;
  const { setTimeout: setT, clearTimeout: clearT } = globalThis;
  globalThis.setTimeout = ((fn: (...args: unknown[]) => void, ms?: number, ...args: unknown[]) => {
    if ((ms ?? 0) < 1_000) return setT(fn, ms, ...args);
    set++;
    const id = setT((...a: unknown[]) => {
      pending.delete(id);
      fn(...a);
    }, ms, ...args);
    pending.add(id);
    return id;
  }) as typeof setTimeout;
  globalThis.clearTimeout = ((id?: Parameters<typeof clearTimeout>[0]) => {
    pending.delete(id);
    clearT(id);
  }) as typeof clearTimeout;
  try {
    await run();
  } finally {
    globalThis.setTimeout = setT;
    globalThis.clearTimeout = clearT;
  }
  return { set, left: pending.size };
}

test("numeric code: a claim posted with the answer is on the candidate at once", async () => {
  const { a, b } = await twoDevices();
  const { id, pairing } = await openedBy(a, b);
  const code = "48151623";
  // The existing device reads nothing until both are posted: they come in one batch.
  const both = gate();
  const api: InitiatorDeps["api"] = {
    postPairingMessage: a.api.postPairingMessage.bind(a.api),
    pairingMessages: async (...args) => {
      await both.opened;
      return a.api.pairingMessages(...args);
    },
  };
  const answering = answerByHand(b, id, code, { claim: claimOf(OLD) }).then(both.open);
  const c = await runCodeInitiator(initiatorDeps(a, { api }), pairing, code);
  await answering;
  assert.equal(c.replaces, OLD);
  assert.equal(await completePairing(completeDeps(a), c), "delivered");
});

test("numeric code: a claim that comes while the fingerprints are compared goes with the candidate taken", async () => {
  const { a, b } = await twoDevices();
  const { id, pairing } = await openedBy(a, b);
  const code = "27182818";
  const late = gate();
  const run = new CodeRun(initiatorDeps(a));
  const answering = answerByHand(b, id, code, { claim: claimOf(OLD), after: late.opened });
  const c = await run.start(pairing, code);
  assert.equal(c.replaces, null, "it had not come with the answer");
  late.open();
  await answering;
  await settles(() => run.claimed !== null);
  const taken = run.take(c);
  assert.equal(taken.replaces, OLD);
  assert.ok(run.ended, "taking the candidate ends the run");
  assert.equal(await completePairing(completeDeps(a), taken), "delivered");
});

test("numeric code: confirmed before the claim came, the delivery goes at once with none, and nothing comes after", async () => {
  const { hub, a, b } = await twoDevices();
  const { id, pairing } = await openedBy(a, b);
  const code = "31415926";
  const late = gate();
  // Each read after the answer hangs: taking the candidate must not wait on one.
  const held = scriptedApi(a, () => "hang");
  const run = new CodeRun(initiatorDeps(a, { api: held.api, claimWaitMs: 60_000 }));
  const answering = answerByHand(b, id, code, { claim: claimOf(OLD), after: late.opened });
  const c = await run.start(pairing, code);
  await settles(() => held.hung.length === 1);
  const taken = run.take(c);
  assert.equal(taken.replaces, null, "a claim not come by then counts as none");
  assert.equal(held.hung[0]?.aborted, true, "the read still out is aborted");
  assert.equal(await completePairing(completeDeps(a), taken), "delivered");
  assert.equal(hub.mail.filter((m) => m.recipient === b.deviceId).length, 1, "one delivery");
  late.open();
  await answering;
  await pause(20);
  assert.equal(held.times.length, 1, "nothing is read after the run ended");
  assert.equal(run.claimed, null, "and the claim that came after is not taken");
});

test("numeric code: looking for the claim ends at its deadline, a read that never returns and all", async () => {
  const { a, b } = await twoDevices();
  const { id, pairing } = await openedBy(a, b);
  const code = "14142135";
  const late = gate();
  const held = scriptedApi(a, () => "hang");
  const found: string[] = [];
  const answering = answerByHand(b, id, code, { claim: claimOf(OLD), after: late.opened });
  const c = await runCodeInitiator(initiatorDeps(a, { api: held.api, claimWaitMs: 200, onClaim: (r) => found.push(r) }), pairing, code);
  const answered = Date.now();
  await settles(() => held.hung[0]?.aborted === true, 3_000);
  const took = Date.now() - answered;
  assert.equal(held.hung[0]?.aborted, true, "its read, still out, is aborted at the deadline");
  assert.ok(took >= 150 && took < 1_500, `at the deadline (${took} ms after the answer)`);
  late.open();
  await answering;
  await pause(20);
  assert.deepEqual(found, [], "a claim after the deadline is dropped");
  assert.equal(held.times.length, 1, "and nothing is read after it");
  abandonCandidate(c);
});

test("numeric code: ending the run stops the look at once, in a pause or with a read out, and leaves no timer", async () => {
  const { a, b } = await twoDevices();
  for (const [what, step, pollMs] of [
    ["in a pause", "pass", 60_000],
    ["with a read out", "hang", 1],
  ] as const) {
    const { id, pairing } = await openedBy(a, b);
    const code = what === "in a pause" ? "16180339" : "57721566";
    const late = gate();
    // The answer is there at the first read: the only long pause is the look's.
    const answered = gate();
    const held = scriptedApi(a, () => step, answered.opened);
    const found: string[] = [];
    const control = new AbortController();
    const answering = answerByHand(b, id, code, { claim: claimOf(OLD), after: late.opened, answered: answered.open });
    const timers = await longTimersLeft(async () => {
      const c = await runCodeInitiator(initiatorDeps(a, { api: held.api, pollMs, claimWaitMs: 120_000, signal: control.signal, onClaim: (r) => found.push(r) }), pairing, code);
      if (step === "hang") await settles(() => held.hung.length === 1);
      control.abort();
      abandonCandidate(c);
      await pause(10);
    });
    assert.ok(timers.set >= 1, `${what}: the look set its deadline (${timers.set})`);
    assert.equal(timers.left, 0, `${what}: no timer left once it ended`);
    if (step === "hang") assert.equal(held.hung[0]?.aborted, true, `${what}: the read still out is aborted`);
    const reads = held.times.length;
    late.open();
    await answering;
    await pause(20);
    assert.equal(held.times.length, reads, `${what}: nothing read after`);
    assert.deepEqual(found, [], `${what}: no claim after the run ended`);
  }
});

test("numeric code: the look asks the clock again, so a deadline timer that fires late lets nothing past it", async () => {
  const { a, b } = await twoDevices();
  const realNow = Date.now;
  /** The clock `ms` ahead while `during` runs: the deadline passed, its own timer not fired yet (a page put to sleep). */
  const ahead = async (ms: number, during: () => Promise<unknown>) => {
    Date.now = () => realNow() + ms;
    try {
      await during();
    } finally {
      Date.now = realNow;
    }
  };
  // A pause that ends past the deadline: no read after it.
  {
    const { id, pairing } = await openedBy(a, b);
    const answered = gate();
    const held = scriptedApi(a, () => "pass", answered.opened);
    const found: string[] = [];
    const answering = answerByHand(b, id, "20202020", { answered: answered.open });
    const c = await runCodeInitiator(initiatorDeps(a, { api: held.api, pollMs: 50, claimWaitMs: 60_000, onClaim: (r) => found.push(r) }), pairing, "20202020");
    await answering;
    await ahead(120_000, () => pause(200));
    assert.equal(held.times.length, 0, "no read once the pause ended past the deadline");
    abandonCandidate(c);
  }
  // A read that comes back past the deadline, the claim in it: dropped.
  {
    const { id, pairing } = await openedBy(a, b);
    const answered = gate();
    const late = gate();
    const back = gate();
    const held = scriptedApi(a, () => back.opened, answered.opened);
    const found: string[] = [];
    const answering = answerByHand(b, id, "30303030", { claim: claimOf(OLD), after: late.opened, answered: answered.open });
    const c = await runCodeInitiator(initiatorDeps(a, { api: held.api, pollMs: 1, claimWaitMs: 60_000, onClaim: (r) => found.push(r) }), pairing, "30303030");
    await settles(() => held.times.length === 1);
    late.open();
    await answering;
    await ahead(120_000, async () => {
      back.open();
      await pause(100);
    });
    await pause(50);
    assert.deepEqual(found, [], "a claim read past the deadline is not taken");
    assert.equal(held.times.length, 1, "and nothing is read after");
    abandonCandidate(c);
  }
});

test("numeric code: a run ended before its hello goes posts nothing, and the code is not spent", async () => {
  const { a, b } = await twoDevices();
  const { id, pairing } = await openedBy(a, b);
  let posts = 0;
  const api: InitiatorDeps["api"] = {
    postPairingMessage: async (...args) => {
      posts++;
      return a.api.postPairingMessage(...args);
    },
    pairingMessages: a.api.pairingMessages.bind(a.api),
  };
  const run = new CodeRun(initiatorDeps(a, { api }));
  const started = run.start(pairing, "40404040");
  run.end();
  await assert.rejects(started, { name: "AbortError" });
  assert.equal(posts, 0, "no hello");
  assert.deepEqual(await b.api.pairingMessages(b.session.token, id, 0), [], "the pairing holds nothing: the code can still be used");
});

test("numeric code: the look follows the hub — gone or refused ends it, offline or held back asks again, never sooner than told", async () => {
  const { a, b } = await twoDevices();
  for (const [what, error] of [
    ["the pairing is gone", new HubApiError(404, "not_found", "no such pairing")],
    ["refused", new HubApiError(403, "forbidden", "not yours")],
    ["held back past the deadline", new HubApiError(429, "rate", "slow down", { retryAfterMs: 60_000 })],
  ] as const) {
    const { id, pairing } = await openedBy(a, b);
    const held = scriptedApi(a, () => error);
    const found: string[] = [];
    const answering = answerByHand(b, id, "11235813");
    const c = await runCodeInitiator(initiatorDeps(a, { api: held.api, claimWaitMs: 5_000, onClaim: (r) => found.push(r) }), pairing, "11235813");
    await answering;
    await settles(() => held.times.length > 0);
    await pause(30);
    assert.equal(held.times.length, 1, `${what}: not asked again`);
    assert.deepEqual(found, [], what);
    abandonCandidate(c);
  }
  // Offline twice, then held back for 100 ms: asked again each time, the second time no sooner than told, and the claim is read.
  const { id, pairing } = await openedBy(a, b);
  const steps: ("pass" | Error)[] = [new TypeError("Failed to fetch"), new TypeError("Failed to fetch"), new HubApiError(429, "rate", "slow down", { retryAfterMs: 100 })];
  const held = scriptedApi(a, (read) => steps[read - 1] ?? "pass");
  const found: string[] = [];
  const late = gate();
  const answering = answerByHand(b, id, "62831853", { claim: claimOf(OLD), after: late.opened });
  const c = await runCodeInitiator(initiatorDeps(a, { api: held.api, claimWaitMs: 5_000, onClaim: (r) => found.push(r) }), pairing, "62831853");
  late.open();
  await answering;
  await settles(() => found.length > 0, 3_000);
  assert.deepEqual(found, [OLD]);
  assert.ok(held.times.length >= 4, `asked again through it all (${held.times.length} reads)`);
  const waited = held.times[3]! - held.times[2]!;
  assert.ok(waited >= 95, `no sooner than the hub said (${waited} ms)`);
  abandonCandidate(c);
});

test("numeric code: a claim under another secret, or a delivery's MAC on a claim's bytes, is no claim", async () => {
  const { a, b } = await twoDevices();
  const { id, pairing } = await openedBy(a, b);
  const code = "27182818";
  const run = new CodeRun(initiatorDeps(a, { claimWaitMs: 300 }));
  const answering = answerByHand(b, id, code, {
    claim: async (secret) => {
      await b.api.postPairingMessage(b.session.token, id, "responder", encodeClaim(await createClaim(OLD, new Uint8Array(32).fill(7))));
      const body = encodeClaim(await createClaim(OLD, secret)).subarray(0, -32);
      return concat(body, await pairingTag(secret, [utf8("delivery"), body]));
    },
  });
  const c = await run.start(pairing, code);
  await answering;
  await pause(400);
  assert.equal(run.take(c).replaces, null);
  abandonCandidate(c);
});

test("only a device id a reader takes is written as replaced, in an offer or a claim", async () => {
  const { b } = await twoDevices();
  const r = responderFor(b);
  const offer = offerFromText(await r.startOffer());
  r.stop();
  const badReplaces = (e: unknown) => e instanceof PairingError && e.kind === "badReplaces";
  for (const id of ["", "d".repeat(MAX_REPLACES_LEN + 1), "d".repeat(70_000), "d-7654 zyxw", "d-7654\nzyxw", "d-7654é"]) {
    assert.throws(() => encodeOffer({ ...offer, replaces: id }), badReplaces, JSON.stringify(id.slice(0, 30)));
    assert.throws(() => offerText({ ...offer, replaces: id }), badReplaces);
    await assert.rejects(createClaim(id, new Uint8Array(32)), badReplaces);
    assert.throws(() => encodeClaim({ replaces: id, tag: new Uint8Array(32) }), badReplaces);
  }
  for (const id of [OLD, "d", "~".repeat(MAX_REPLACES_LEN)]) {
    assert.equal(offerFromText(offerText({ ...offer, replaces: id })).replaces, id);
    const claim = await createClaim(id, new Uint8Array(32));
    assert.equal(decodeClaim(encodeClaim(claim)).replaces, id);
  }
});
