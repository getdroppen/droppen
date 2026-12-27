/*
 * Adding a second device, both ends (architecture doc §1 "新设备如何拿到钥";
 * the constructions are `lib/e2e/pairing.ts` and `pake.ts`).
 *
 * The new device (`PairingResponder`) is signed in and registered at the hub
 * but not in the chain. It offers either
 *
 * - a QR code / pasteable text, `RHP1-<base32>` of its {@link Offer}: the
 *   account, its id, its two public keys and a one-time secret `s` that stays
 *   in this page's memory; or
 * - an 8-digit code: it opens a pairing at the hub (`POST /v1/pairings`),
 *   waits for the existing device's hello, runs CPace as the responder with
 *   `channelId(account, itself)`, and posts its answer — once: one run per
 *   code, and any failure means a fresh code ("start again"), never the same.
 *
 * Either way it then waits for a pairing delivery in its mailbox (purpose 3),
 * checks its MAC with `s` (or the run's pairing secret), fetches and verifies
 * the chain from genesis, opens the delivery against it (the account key's
 * fingerprint, a current full sender with the keys it names, this device
 * listed with its own keys, every user key the one the chain committed) and
 * keeps the `UK` epochs — and only then pins the account and says "paired".
 * A browser that has not pinned the account takes keys no other way.
 *
 * A device already in the chain that has no keys (or never pinned) pairs
 * again the same way: a new offer or code, and the existing device, seeing it
 * listed with these very keys, sends a delivery MAC'd with the NEW secret
 * without adding it twice.
 *
 * A browser that joined with a passkey and waits (`docs/passkeys.md` §4.6)
 * offers itself the same way, and this is how it is approved: the existing
 * device approves it (`approveDevice`, `setAdmin`) only when the keys the
 * offer or the code run authenticated are the ones its join named, and the
 * join still waits (`CloudAccount.pairDevice`) — then mails the delivery.
 *
 * The existing device (`candidateFromOffer` / `runCodeInitiator`, then
 * `completePairing`) reads the offer, or runs CPace as the initiator against
 * the pairing the user picked and checks the answer — a wrong code aborts the
 * run on both ends (it closes the pairing, which the new device sees) — shows
 * the new device's fingerprint to confirm, then signs "add device" for exactly
 * the offered or answered keys and mails the delivery.
 *
 * Messages on the hub's pairing rendezvous, as hex bodies: the initiator's
 * `encodePakeHello` (`sid ‖ share`), then the responder's `encodePakeAnswer`
 * — and, from a new device that names the device it takes the place of, its
 * `encodeClaim` right after the answer, which the existing device takes if
 * it came by the time the fingerprints match ({@link Candidate.replaces}):
 * the delivery never waits for it.
 * Only the new device, which opened the pairing, closes it (`DELETE`): once
 * its delivery arrived or it gave up waiting. It answers one hello only, so a
 * code is spent on its first run either way. Before it has answered, the
 * pairing going away means the code expired; after, only the delivery (or
 * its absence) tells.
 */
import {
  type Action,
  type Bytes,
  ChainState,
  channelId,
  checkClaimTag,
  checkDeliveryTag,
  copy,
  Cpace,
  createDelivery,
  decodeClaim,
  decodeDelivery,
  decodePakeAnswer,
  decodePakeHello,
  type Delivery,
  encodeDelivery,
  encodePakeAnswer,
  encodePakeHello,
  equal,
  type NoiseKeyPair,
  newPairingCode,
  newSid,
  type Offer,
  offerFromText,
  offerText,
  openDelivery,
  type PakeHello,
  pakeAnswer,
  PairingError,
  Serial,
  utf8,
  verifyPakeAnswer,
} from "@/lib/e2e";
import { deviceFingerprint, joinAction } from "./account";
import { type HubApi, HubApiError, hubErrorKind, isNetworkError, knownMailPurpose, MAIL_MACHINE_KEY, MAIL_PAIRING, type PairingMessage, type PairingSummary } from "./api";
import { WrapChanged } from "./local-wrap";
import { Answers, heldFor, Pauses, spaced, type ThisPage, thisPage } from "./patience";

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * What stopped a pairing, for the screen to say in words and to offer the
 * way on that can work (`features/cloud/pairing-screen.tsx`). The hub's own
 * message never reaches the screen: it stays in the state's `message`, for
 * the console.
 */
export type PairingCause =
  /** This device may no longer open a numeric code (403 `pairing_window_closed`): it signed in too long ago. */
  | "windowClosed"
  /** The account has as many codes open as it may (429 `too_many_pairings`); each lapses after {@link DELIVERY_TIMEOUT_MS}. */
  | "tooMany"
  /** The code lapsed before anyone typed it (its pairing is gone: 404 `not_found`). */
  | "expired"
  /** The code's pairing took all the messages it may (429 `pairing_full`). */
  | "full"
  /** The code was typed, but did not check out, or no device confirmed it in time. */
  | "wrongCode"
  /** Keys arrived, but do not verify against the account's chain. */
  | "badDelivery"
  /** The hub holds this device back for a while (429 `rate`). */
  | "rate"
  /** The hub could not be reached: as a code was asked for, or, as a {@link PairingTrouble}, for longer than a moment. */
  | "offline"
  /** The same, of a hub that answers with an error of its own (5xx). */
  | "unavailable"
  | "other";

/** What a failed request to the hub means for the pairing. */
export function pairingCause(error: unknown): PairingCause {
  if (isNetworkError(error)) return "offline";
  if (!(error instanceof HubApiError)) return "other";
  if (error.status === 404 && error.code === "not_found") return "expired";
  switch (hubErrorKind(error)) {
    case "pairingWindowClosed":
      return "windowClosed";
    case "tooManyPairings":
      return "tooMany";
    case "pairingFull":
      return "full";
    case "rate":
      return "rate";
    case "unavailable":
      return "unavailable";
    default:
      return "other";
  }
}

/** A cause that may pass by itself: what waits for the other device waits through it ({@link PairingResponder}). */
export type PairingTrouble = Extract<PairingCause, "offline" | "unavailable" | "rate">;
const passing = (cause: PairingCause): cause is PairingTrouble => cause === "offline" || cause === "unavailable" || cause === "rate";

/** How long the hub may stay unreachable (or unwell) before a waiting pairing gives up, where nothing else is said ({@link ResponderDeps.graceMs}). */
export const TRANSIENT_GRACE_MS = 60_000;
/** Between two tries while the hub is not reached, at most: the browser does not always say that the network is back. */
const RETRY_MS = 5_000;
/** A try that took this long to fail is said at once ({@link PairingResponder.trouble}); others once they are two in a row. */
const SAY_MS = 5_000;

/** The new device's side of the screen. */
export type ResponderState =
  | { kind: "idle" }
  | { kind: "offer"; text: string; fingerprint: string }
  | { kind: "opening" }
  /** `expiresMs`: when the code lapses at the hub, in this page's clock ({@link DELIVERY_TIMEOUT_MS} after it opened). */
  | { kind: "code"; code: string; fingerprint: string; expiresMs: number }
  | { kind: "answered"; code: string; fingerprint: string }
  | { kind: "verifying" }
  | { kind: "paired"; epochs: number[] }
  /** `message`: the error as it came (the hub's words, or the page's), for the console only. */
  | { kind: "failed"; reason: "codeFailed" | "badDelivery" | "error"; cause: PairingCause; message: string; retryAfterMs?: number };

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error));
const retryAfterOf = (error: unknown) => (error instanceof HubApiError ? error.retryAfterMs : undefined);

/** The chain a delivery is checked against could not be read (`reason`): no word on the delivery itself. */
class ChainUnread extends Error {
  constructor(readonly reason: unknown) {
    super(`the account's chain could not be read: ${messageOf(reason)}`);
    this.name = "ChainUnread";
  }
}

export interface ResponderDeps {
  api: Pick<HubApi, "mailbox" | "ackMail" | "openPairing" | "pairingMessages" | "postPairingMessage" | "closePairing">;
  token: string;
  account: string;
  device: string;
  signPublic: Bytes;
  noise: NoiseKeyPair;
  /** The chain fetched and verified from genesis (genesis pinned), as it stands now. */
  chain(): Promise<ChainState | null>;
  /** Keep the delivered `UK` epochs (encrypted at rest); the caller zeroes them after. */
  storeUserKeys(keys: { epoch: number; key: Bytes }[]): Promise<void>;
  pollMs?: number;
  /** How many times to re-fetch a chain that does not list this device yet. */
  chainRetries?: number;
  /** How long to wait for a delivery after answering a code (a wrong code never brings one). */
  deliveryTimeoutMs?: number;
  /** The 8 digits to answer with, where the other device has them already (a join code's: `joinPairingCode`); else made up as one is opened, to be typed there. */
  code?: string;
  /**
   * Only for a device that pinned the account before (it missed a
   * rotation's mail): take the keys mailed to it (purpose 1) and say which
   * epochs it now holds, `null` if none. Never given to a browser that has not
   * pinned the account — it takes keys only from a delivery MAC'd with this
   * screen's secret.
   */
  adopted?: () => Promise<number[] | null>;
  /**
   * Whether a request failed because the hub turned this device away, not
   * this pairing (`CloudAccount.turnedAway`): starting again would only fail
   * again. The app has a page for that, so the pairing ends without a word.
   */
  turnedAway?: (error: unknown) => boolean;
  now?: () => number;
  page?: ThisPage;
  /** {@link TRANSIENT_GRACE_MS}, or longer: `Infinity`, for as long as what it waits for may still come. */
  graceMs?: number;
}

/** The pairing rendezvous's own lifetime: no delivery can come later than this. */
export const DELIVERY_TIMEOUT_MS = 10 * 60 * 1000;

/**
 * The new device: offers itself, answers one code run, waits for its delivery.
 *
 * Asked to, it waits on while the hub is not reached, however long that is: a
 * phone that waits is locked and put away while the person is at the other
 * device, and what it showed still works as it is back. That adds nothing to
 * what a code is good for. The hub keeps its ten minutes and drops it; one not
 * typed by then is over here too, the hub reached or not. The first run is the
 * only one ever answered. And once it is answered, only a round the hub took
 * part in ends the wait for the keys: they may be in the mailbox already.
 */
export class PairingResponder {
  state: ResponderState = { kind: "idle" };
  /** Why nothing is heard from the hub, for longer than a moment; `null` while it answers. What is shown still works. */
  trouble: PairingTrouble | null = null;
  private readonly listeners = new Set<(s: ResponderState) => void>();
  private readonly troubleListeners = new Set<(t: PairingTrouble | null) => void>();
  /** The secrets a delivery may be MAC'd with: the QR's `s`, a code run's pairing secret. */
  private secrets: Bytes[] = [];
  private pairing: string | null = null;
  private after = 0;
  private answered = false;
  private running = false;
  private stopped = false;
  private fingerprint = "";
  private qrText: string | null = null;
  private code: string | null = null;
  private codeExpiresMs = 0;
  private opening: Promise<string> | null = null;
  private answeredAt = 0;
  /** The answer to the run, until the hub has it. */
  private reply: Bytes | null = null;
  /** Rounds the hub took no part in, in a row. */
  private misses = 0;
  /** Since when, 0 while it answers. */
  private missingSince = 0;
  private readonly serial = new Serial();
  private readonly pauses = new Pauses();
  private readonly answers = new Answers();

  constructor(private readonly deps: ResponderDeps) {}

  onState(fn: (s: ResponderState) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private set(next: ResponderState): void {
    this.state = next;
    for (const fn of [...this.listeners]) fn(next);
  }

  onTrouble(fn: (t: PairingTrouble | null) => void): () => void {
    this.troubleListeners.add(fn);
    return () => this.troubleListeners.delete(fn);
  }

  private inTrouble(next: PairingTrouble | null): void {
    if (next === this.trouble) return;
    this.trouble = next;
    for (const fn of [...this.troubleListeners]) fn(next);
  }

  private done(): boolean {
    return this.stopped || this.state.kind === "paired" || this.state.kind === "failed";
  }

  /** Show the QR code / text: a fresh `s`, kept in memory only. */
  async startOffer(): Promise<string> {
    this.fingerprint ||= await deviceFingerprint(this.deps.signPublic, this.deps.noise.publicKey);
    if (!this.qrText) {
      const secret = crypto.getRandomValues(new Uint8Array(32));
      this.secrets.push(secret);
      const offer: Offer = { account: this.deps.account, device: this.deps.device, signKey: this.deps.signPublic, dhKey: this.deps.noise.publicKey, secret };
      this.qrText = offerText(offer);
    }
    if (!this.answered) this.set({ kind: "offer", text: this.qrText, fingerprint: this.fingerprint });
    this.loop();
    return this.qrText;
  }

  /** Whether a code is open at the hub for this responder, on screen or not (behind the QR code tab): `startCode` shows it again. */
  get holdsCode(): boolean {
    return this.pairing !== null && this.code !== null && !this.done();
  }

  /** Show a numeric code instead: one pairing, one run (the one already open — or being opened — shown again, if there is one). */
  startCode(): Promise<string> {
    if (this.pairing && this.code) {
      if (!this.done()) this.showCode();
      return Promise.resolve(this.code);
    }
    this.opening ??= this.openCode().finally(() => {
      this.opening = null;
    });
    return this.opening;
  }

  private async openCode(): Promise<string> {
    this.fingerprint ||= await deviceFingerprint(this.deps.signPublic, this.deps.noise.publicKey);
    this.set({ kind: "opening" });
    const code = this.deps.code ?? newPairingCode();
    try {
      this.pairing = await this.deps.api.openPairing(this.deps.token, this.deps.device);
    } catch (error) {
      this.failed("error", error);
      throw error;
    }
    if (this.stopped) {
      // The screen went away while the hub opened it: nobody will show this code.
      const pairing = this.pairing;
      this.pairing = null;
      void this.deps.api.closePairing(this.deps.token, pairing).catch(() => undefined);
      return code;
    }
    this.code = code;
    this.codeExpiresMs = (this.deps.now ?? Date.now)() + DELIVERY_TIMEOUT_MS;
    this.showCode();
    this.loop();
    return code;
  }

  private showCode(): void {
    const code = this.code!;
    this.set(this.answered && !this.reply ? { kind: "answered", code, fingerprint: this.fingerprint } : { kind: "code", code, fingerprint: this.fingerprint, expiresMs: this.codeExpiresMs });
  }

  stop(): void {
    this.stopped = true;
    const pairing = this.pairing;
    if (pairing && this.state.kind !== "paired") void this.deps.api.closePairing(this.deps.token, pairing).catch(() => undefined);
    for (const s of this.secrets) s.fill(0);
    this.secrets = [];
    this.pauses.end();
  }

  private fail(reason: "codeFailed" | "badDelivery" | "error", cause: PairingCause, message: string, retryAfterMs?: number): void {
    if (this.done()) return;
    console.warn(`pairing: ${cause}: ${message}`);
    this.set(retryAfterMs === undefined ? { kind: "failed", reason, cause, message } : { kind: "failed", reason, cause, message, retryAfterMs });
    this.stop();
  }

  /** A request's `error` ends it: this pairing, or the device's whole wait ({@link ResponderDeps.turnedAway}). */
  private failed(reason: "codeFailed" | "error", error: unknown, cause = pairingCause(error)): void {
    if (this.done()) return;
    if (this.deps.turnedAway?.(error)) return this.stop();
    this.fail(reason, cause, messageOf(error), retryAfterOf(error));
  }

  private loop(): void {
    if (this.running) return;
    this.running = true;
    const off = (this.deps.page ?? thisPage).onBack(() => {
      this.answers.cut();
      this.pauses.wake();
    });
    void (async () => {
      const every = this.deps.pollMs ?? 2000;
      while (!this.done()) {
        // The hub is not there to say that the code ran out.
        if (this.misses > 0 && this.codeLeftMs() <= 0) {
          this.fail("codeFailed", "expired", "the code expired while the hub was not reached");
          break;
        }
        let wait = every;
        let held = 0;
        const from = Date.now();
        try {
          await this.tick();
          this.misses = 0;
          this.missingSince = 0;
          this.inTrouble(null);
        } catch (error) {
          const cause = pairingCause(error);
          this.missingSince ||= (this.deps.now ?? Date.now)();
          if (passing(cause) && (this.deps.now ?? Date.now)() - this.missingSince < (this.deps.graceMs ?? TRANSIENT_GRACE_MS)) {
            this.misses++;
            console.warn(`pairing: ${cause}, still waiting: ${messageOf(error)}`);
            if (this.misses > 1 || Date.now() - from >= SAY_MS) this.inTrouble(cause);
            const left = this.codeLeftMs();
            held = Math.min(heldFor(error), left);
            wait = Math.min(spaced(every, this.misses, RETRY_MS), left);
          } else this.failed("error", error);
        }
        if (this.done()) break;
        await this.pauses.pause(wait, held);
      }
      off();
      this.running = false;
    })();
  }

  /** How long the code can still be typed, by this page's clock; no end where none waits to be. */
  private codeLeftMs(): number {
    if (!this.pairing || (this.answered && !this.reply) || this.state.kind === "verifying") return Number.POSITIVE_INFINITY;
    return Math.max(0, this.codeExpiresMs - (this.deps.now ?? Date.now)());
  }

  /** One round: the mailbox first (a delivery ends it all), then the code run. Serialised. */
  tick(): Promise<void> {
    return this.serial.run(() => this.round());
  }

  private async round(): Promise<void> {
    if (this.done()) return;
    if (await this.checkMail()) return;
    if (this.deps.adopted) {
      const epochs = await this.deps.adopted();
      if (epochs?.length) {
        const pairing = this.pairing;
        this.pairing = null;
        if (pairing) await this.deps.api.closePairing(this.deps.token, pairing).catch(() => undefined);
        this.set({ kind: "paired", epochs });
        for (const s of this.secrets) s.fill(0);
        this.secrets = [];
        return;
      }
    }
    const now = (this.deps.now ?? Date.now)();
    if (this.answered && now > this.answeredAt + (this.deps.deliveryTimeoutMs ?? DELIVERY_TIMEOUT_MS)) {
      return this.fail("codeFailed", "wrongCode", "no device sent this device its keys: if the code was wrong, start again");
    }
    if (!this.pairing || (this.answered && !this.reply) || this.state.kind === "verifying") return;
    let messages;
    try {
      messages = await this.answers.in(this.deps.api.pairingMessages(this.deps.token, this.pairing, this.after));
    } catch (error) {
      if (error instanceof HubApiError && error.status === 404) {
        // Expired before anyone typed the code.
        this.pairing = null;
        return this.fail("codeFailed", "expired", "the code expired or was not accepted");
      }
      throw error;
    }
    for (const m of messages) {
      this.after = Math.max(this.after, m.n);
      // It got there; only the hub's word on it did not come back.
      if (m.from === "responder" && this.reply && equal(m.body, this.reply)) this.replied();
      if (m.from !== "initiator" || this.answered) continue;
      // One run per code: whatever happens next, this code is spent.
      this.answered = true;
      this.answeredAt = (this.deps.now ?? Date.now)();
      let hello: PakeHello;
      try {
        hello = decodePakeHello(m.body);
        const ci = channelId(this.deps.account, this.deps.device);
        const run = await Cpace.start("responder", utf8(this.code!), ci, hello.sid);
        const keys = await run.finish(hello.share);
        const answer = await pakeAnswer(hello, run.share, this.deps.device, this.deps.signPublic, this.deps.noise.publicKey, keys);
        // Before it goes: the keys may come though word of it never did.
        this.secrets.push(keys.pairSecret);
        keys.confirmInitiator.fill(0);
        keys.confirmResponder.fill(0);
        this.reply = encodePakeAnswer(answer);
      } catch (error) {
        return this.failed("codeFailed", error, "wrongCode");
      }
    }
    if (!this.reply) return;
    try {
      await this.answers.in(this.deps.api.postPairingMessage(this.deps.token, this.pairing, "responder", this.reply));
    } catch (error) {
      // The same answer once more, unless it is there after all (above): never another run.
      if (passing(pairingCause(error))) throw error;
      // The code lapsed, or the pairing took all it may.
      return this.failed("codeFailed", error);
    }
    this.replied();
  }

  /** The hub has the answer. */
  private replied(): void {
    this.reply = null;
    if (!this.done()) this.set({ kind: "answered", code: this.code!, fingerprint: this.fingerprint });
  }

  private ack(id: string): Promise<void> {
    return this.answers.in(this.deps.api.ackMail(this.deps.token, id));
  }

  /** A delivery whose MAC checks with one of this page's secrets: verify it all, keep the keys, say "paired". */
  private async checkMail(): Promise<boolean> {
    const mail = await this.answers.in(this.deps.api.mailbox(this.deps.token));
    for (const m of mail) {
      if (m.purpose !== MAIL_PAIRING) {
        // Keys mailed to a device pairing again, and other devices' requests,
        // are for once it is in (`receiveMail`); a purpose no page knows —
        // or a machine's key, never a device's — is acknowledged, not left
        // to fill the mailbox (relay-and-plans §6).
        if (m.purpose === MAIL_MACHINE_KEY || !knownMailPurpose(m.purpose)) await this.ack(m.id).catch(() => undefined);
        continue;
      }
      let delivery: Delivery;
      try {
        delivery = decodeDelivery(m.sealed);
      } catch {
        await this.ack(m.id);
        continue;
      }
      let secret: Bytes | null = null;
      for (const s of this.secrets) {
        try {
          await checkDeliveryTag(delivery, s);
          secret = s;
          break;
        } catch {
          // another secret's
        }
      }
      if (!secret) {
        // Made for an earlier screen (or by nobody who saw this one): of no use.
        await this.ack(m.id);
        continue;
      }
      this.set({ kind: "verifying" });
      let keys: { epoch: number; key: Bytes }[] | null = null;
      try {
        try {
          // The device that signed "add device" mailed after appending it; a
          // hub slow to serve that entry gets a few more tries.
          const retries = this.deps.chainRetries ?? 5;
          for (let attempt = 0; ; attempt++) {
            const chain = await this.deps.chain().catch((error: unknown) => {
              throw new ChainUnread(error);
            });
            if (!chain) throw new PairingError("notListed", "the account has no chain");
            try {
              keys = await openDelivery(delivery, secret, chain, this.deps.device, this.deps.signPublic, this.deps.noise);
              break;
            } catch (error) {
              if (!(error instanceof PairingError && error.kind === "notListed") || attempt >= retries) throw error;
              await sleep(this.deps.pollMs ?? 2000);
            }
          }
        } catch (error) {
          // The chain was not read (offline, the hub unwell): nothing is known of the delivery yet. It stays in the
          // mailbox for the next round, which `loop` waits for through a moment offline.
          if (error instanceof ChainUnread) throw error.reason;
          await this.ack(m.id).catch(() => undefined);
          this.fail("badDelivery", "badDelivery", messageOf(error));
          return true;
        }
        // Kept, then acknowledged: keys the key store did not commit leave the
        // delivery in the mailbox. One whose local key another page replaced
        // meanwhile takes them on the next round, under the key kept then; any
        // other failure ends the pairing (`loop`), the delivery unacknowledged.
        try {
          await this.deps.storeUserKeys(keys);
        } catch (error) {
          if (!(error instanceof WrapChanged)) throw error;
          console.warn(`pairing: keys not kept yet, the next round tries again: ${error.message}`);
          return true;
        }
      } finally {
        for (const k of keys ?? []) k.key.fill(0);
      }
      // It is in, whether the hub heard so or the network went just then: asked for once more, a delivery the hub did drop
      // would never come. One left there is stale to the app, which drops it (`receiveMail`).
      await this.ack(m.id).catch((error: unknown) => {
        if (!passing(pairingCause(error))) throw error;
        console.warn(`pairing: the delivery is not acknowledged: ${messageOf(error)}`);
      });
      const pairing = this.pairing;
      this.pairing = null;
      if (pairing) void this.deps.api.closePairing(this.deps.token, pairing).catch(() => undefined);
      this.set({ kind: "paired", epochs: keys.map((k) => k.epoch) });
      for (const s of this.secrets) s.fill(0);
      this.secrets = [];
      return true;
    }
    return false;
  }
}

/** A device to add, as the existing device has it: from an offer, or from a code run. */
export interface Candidate {
  device: string;
  signKey: Bytes;
  dhKey: Bytes;
  /** What the delivery is MAC'd with: the offer's `s`, or the run's pairing secret. */
  secret: Bytes;
  fingerprint: string;
  /**
   * The device it says it takes the place of, in its own words: an offer's
   * `replaces`, or a code run's claim that checks with the run's pairing
   * secret; `null` if it names none. A code run's claim comes after its
   * answer: one that came with the answer is here, one that comes while the
   * fingerprints are compared only through {@link CodeRun.take}, and one
   * that has not come by then counts as none — the delivery never waits for
   * it. Read only, for now: what is offered for removal still follows the
   * hub's `replaces`.
   */
  replaces: string | null;
}

/**
 * How long after a code run's answer the existing device looks for the new
 * device's claim, at most. The new device posts it right after its answer,
 * so it is there within a round trip or two; nothing waits for it, this only
 * bounds the requests made meanwhile.
 */
export const CLAIM_WAIT_MS = 5_000;

/** The pasted or scanned text as a device to add to `chain`'s account. */
export async function candidateFromOffer(text: string, chain: ChainState): Promise<Candidate> {
  const offer = offerFromText(text);
  if (offer.account !== chain.account) throw new PairingError("wrongAccount", "this pairing code is for another account");
  // Already added with these very keys: it is pairing again (its keys never arrived, or it never pinned the account).
  // (Chain v3: a device that does not manage the account pairs again too; a host never pairs.)
  const listed = chain.deviceRecord(offer.device);
  const same = !!listed && equal(listed.info.signKey, offer.signKey) && equal(listed.info.dhKey, offer.dhKey);
  const again = listed?.status.type === "active" && !listed.host && same;
  // Waiting after it joined with a passkey: approved by this pairing — only with the keys it joined with (`CloudAccount.pairDevice`).
  const joining = listed?.status.type === "pending" && listed.viaPasskey !== null;
  if (joining && !same) throw new PairingError("badOffer", "the device that showed this code is not the one that asked to join with a passkey: nothing was approved");
  if ((listed && !again && !joining) || chain.machine(offer.device)) throw new PairingError("badOffer", `${offer.device} is already in the chain`);
  return {
    device: offer.device,
    signKey: offer.signKey,
    dhKey: offer.dhKey,
    secret: offer.secret,
    fingerprint: await deviceFingerprint(offer.signKey, offer.dhKey),
    replaces: offer.replaces ?? null,
  };
}

export interface InitiatorDeps {
  api: Pick<HubApi, "postPairingMessage" | "pairingMessages">;
  token: string;
  account: string;
  pollMs?: number;
  timeoutMs?: number;
  /** Ends the run: the wait for the answer, and the look for a claim after it. */
  signal?: AbortSignal;
  /**
   * Given, the run looks for a claim that did not come with the answer, from
   * then on for at most {@link CLAIM_WAIT_MS}, and hands one that checks out
   * here — never once `signal` aborted ({@link CodeRun} gives it).
   */
  onClaim?: (replaces: string) => void;
  /** {@link CLAIM_WAIT_MS}, for tests. */
  claimWaitMs?: number;
}

/**
 * Run CPace as the initiator against `pairing` with the code the user typed,
 * and check the answer. One guess per code: the new device answers only the
 * first hello, so a wrong code ends this run here, and the new device, which
 * never gets a delivery, gives up and shows a fresh code. The pairing is the
 * new device's to close.
 */
export async function runCodeInitiator(deps: InitiatorDeps, pairing: PairingSummary, code: string): Promise<Candidate> {
  if (!/^\d{8}$/.test(code)) throw new PairingError("badAnswer", "a pairing code is 8 digits");
  const sid = newSid();
  const run = await Cpace.start("initiator", utf8(code), channelId(deps.account, pairing.device), sid);
  // Ended while CPace started: no hello goes, and the code is not spent.
  deps.signal?.throwIfAborted();
  const hello: PakeHello = { sid, share: run.share };
  await deps.api.postPairingMessage(deps.token, pairing.id, "initiator", encodePakeHello(hello));
  const deadline = Date.now() + (deps.timeoutMs ?? 120_000);
  let after = 0;
  for (;;) {
    deps.signal?.throwIfAborted();
    const messages = await deps.api.pairingMessages(deps.token, pairing.id, after, deps.signal);
    const reply = messages.find((m) => m.from === "responder");
    for (const m of messages) after = Math.max(after, m.n);
    if (reply) {
      // The answer is read: the run is over either way.
      const answer = decodePakeAnswer(reply.body);
      const keys = await run.finish(answer.share);
      await verifyPakeAnswer(answer, hello, keys);
      if (answer.device !== pairing.device) throw new PairingError("badAnswer", "the answer names another device than the pairing");
      keys.confirmInitiator.fill(0);
      keys.confirmResponder.fill(0);
      const candidate: Candidate = {
        device: answer.device,
        signKey: answer.signKey,
        dhKey: answer.dhKey,
        secret: keys.pairSecret,
        fingerprint: await deviceFingerprint(answer.signKey, answer.dhKey),
        // Posted right after the answer, the claim may have come with it.
        replaces: await claimIn(messages, reply.n, keys.pairSecret),
      };
      if (deps.signal?.aborted) {
        abandonCandidate(candidate);
        deps.signal.throwIfAborted();
      }
      // Else looked for while the person compares fingerprints.
      if (candidate.replaces === null && deps.onClaim) void lookForClaim(deps, pairing.id, reply.n, after, copy(keys.pairSecret), deps.onClaim);
      return candidate;
    }
    if (Date.now() > deadline) throw new PairingError("badAnswer", "the new device did not answer");
    await pause(deps.pollMs ?? 1000, deps.signal);
  }
}

/**
 * One code run, as the existing device's screen holds it: from the code
 * typed, across the confirm screen, until its candidate is added or given up.
 * Whoever holds it ends it then, and when it starts another run, the run
 * fails or the screen goes away. Ending it aborts what is still under way —
 * the wait for the answer, or the look for a claim after it, requests and
 * pauses alike — and drops a claim found after.
 */
export class CodeRun {
  private readonly control = new AbortController();
  private claim: string | null = null;

  constructor(private readonly deps: Omit<InitiatorDeps, "signal" | "onClaim">) {}

  get ended(): boolean {
    return this.control.signal.aborted;
  }

  /** The claim that came after the answer so far (`null`: none, or not yet). */
  get claimed(): string | null {
    return this.claim;
  }

  /** {@link runCodeInitiator}, as this run: it ends here if that fails. */
  async start(pairing: PairingSummary, code: string): Promise<Candidate> {
    try {
      const onClaim = (replaces: string) => {
        this.claim = replaces;
      };
      return await runCodeInitiator({ ...this.deps, signal: this.control.signal, onClaim }, pairing, code);
    } catch (error) {
      this.end();
      throw error;
    }
  }

  /**
   * `c`, this run's candidate, as it goes to be added: with the claim that
   * came after its answer, if one did by now, else as it is — and the run
   * ends here, so nothing waits for a claim still to come.
   */
  take(c: Candidate): Candidate {
    this.end();
    return c.replaces === null && this.claim !== null ? { ...c, replaces: this.claim } : c;
  }

  end(): void {
    this.control.abort();
  }
}

/**
 * The claim in `messages`: the first responder message after the answer
 * (numbered `answer`) that decodes and checks with the run's pairing secret,
 * as the device it names; else `null`.
 */
async function claimIn(messages: PairingMessage[], answer: number, secret: Bytes): Promise<string | null> {
  for (const m of messages) {
    if (m.from !== "responder" || m.n <= answer) continue;
    try {
      const claim = decodeClaim(m.body);
      await checkClaimTag(claim, secret);
      return claim.replaces;
    } catch (error) {
      console.warn(`pairing: a message after the answer is no claim: ${messageOf(error)}`);
    }
  }
  return null;
}

/**
 * Look for the claim after the answer (numbered `answer`; messages up to
 * `after` read): every `pollMs`, or as late as the hub asks, until
 * {@link CLAIM_WAIT_MS} after the answer, `deps.signal` aborts, the pairing is
 * gone (the new device closed it, or it lapsed) or the hub refuses for good.
 * The deadline is a timer of its own and aborts a request still out or a
 * pause under way; the clock is asked again after each pause, each request
 * and each check, so a timer that fires late (a page put to sleep) lets
 * nothing run past it either, and nothing found after it (or after
 * `deps.signal`) reaches `found`. `secret` is a copy of the run's
 * pairing secret, zeroed here (the candidate's is zeroed once the delivery
 * is made). Never rejects.
 */
async function lookForClaim(deps: InitiatorDeps, pairing: string, answer: number, after: number, secret: Bytes, found: (replaces: string) => void): Promise<void> {
  const waitMs = deps.claimWaitMs ?? CLAIM_WAIT_MS;
  const until = Date.now() + waitMs;
  const look = new AbortController();
  const end = () => look.abort();
  const timer = setTimeout(end, waitMs);
  deps.signal?.addEventListener("abort", end);
  if (deps.signal?.aborted) end();
  const over = () => look.signal.aborted || Date.now() >= until;
  try {
    let wait = deps.pollMs ?? 1000;
    for (;;) {
      // A wait that would end past the deadline is not begun.
      if (Date.now() + wait > until) return;
      await pause(wait, look.signal);
      if (over()) return;
      wait = deps.pollMs ?? 1000;
      let messages: PairingMessage[] | null;
      try {
        messages = await unlessEnded(deps.api.pairingMessages(deps.token, pairing, after, look.signal), look.signal);
      } catch (error) {
        if (over()) return;
        // The pairing went away, or the hub refuses for good: no claim can come.
        const cause = pairingCause(error);
        if (!passing(cause)) return;
        // A moment offline, the hub unwell or holding this device back: asked again, no sooner than it says.
        wait = Math.max(wait, retryAfterOf(error) ?? 0);
        continue;
      }
      if (messages === null || over()) return;
      for (const m of messages) after = Math.max(after, m.n);
      const replaces = await claimIn(messages, answer, secret);
      if (over()) return;
      if (replaces !== null) {
        found(replaces);
        return;
      }
    }
  } catch (error) {
    console.warn(`pairing: stopped looking for a claim: ${messageOf(error)}`);
  } finally {
    clearTimeout(timer);
    deps.signal?.removeEventListener("abort", end);
    look.abort();
    secret.fill(0);
  }
}

/** Wait `ms`, or less if `signal` aborts first. Never rejects, and leaves no timer behind. */
function pause(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal?.aborted) return resolve();
    const done = () => {
      clearTimeout(timer);
      signal?.removeEventListener("abort", done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal?.addEventListener("abort", done);
  });
}

/**
 * `request`, or `null` once `signal` aborts first: a request that does not
 * heed its signal ends there all the same, and what it brings after is
 * dropped.
 */
function unlessEnded<T>(request: Promise<T>, signal: AbortSignal): Promise<T | null> {
  return new Promise((resolve, reject) => {
    const end = () => resolve(null);
    if (signal.aborted) end();
    else signal.addEventListener("abort", end);
    request.then(
      (value) => {
        signal.removeEventListener("abort", end);
        resolve(value);
      },
      (error: unknown) => {
        signal.removeEventListener("abort", end);
        reject(error);
      },
    );
  });
}

export interface CompleteDeps {
  api: Pick<HubApi, "mail">;
  token: string;
  /** This (full) device. */
  device: string;
  signPublic: Bytes;
  noise: NoiseKeyPair;
  chain(): ChainState;
  /** Sign and append one entry as this device (the addition: `joinAction`'s). */
  append(action: Action): Promise<void>;
  /** Every `UK` epoch held, as bytes for the length of `use`. */
  withUserKeys<T>(use: (keys: { epoch: number; key: Bytes }[]) => Promise<T>): Promise<T>;
}

/**
 * Sign "add device" for exactly the candidate's keys, then mail it every
 * `UK` epoch in a pairing delivery, MAC'd with its secret. For a device the
 * chain lists already with these keys (one pairing again: its keys never
 * arrived, or it never pinned the account) nothing is added twice: the
 * delivery goes again, MAC'd with the secret of the screen it shows now.
 * A delivery that does not go out (the hub's mailbox caps among other
 * things) rejects; the new device can pair again.
 *
 * `opts.admin` (`joinAction`, the default): whether the device manages the
 * account — one that does not exists only on a chain that holds a v3 entry.
 * One that does not gets a delivery with no user key at all (it pins the
 * account all the same) — the machine keys of the hosts that accept it
 * follow by mail (purpose 5).
 */
export async function completePairing(deps: CompleteDeps, c: Candidate, opts: { admin?: boolean } = {}): Promise<"delivered" | "redelivered"> {
  try {
    const listed = deps.chain().deviceRecord(c.device);
    // Pairing again: the device it is (never a host), with these very keys.
    if (listed && (listed.status.type !== "active" || listed.host || !equal(listed.info.signKey, c.signKey) || !equal(listed.info.dhKey, c.dhKey))) {
      throw new PairingError("badOffer", `${c.device} is in the chain already, but not as this device`);
    }
    if (!listed) await deps.append(joinAction({ id: c.device, signKey: c.signKey, dhKey: c.dhKey }, { host: false, admin: opts.admin ?? true }, deps.chain()));
    // User keys only to a device that manages the account (§3.3).
    const admin = deps.chain().admin(c.device) !== undefined;
    const delivery = admin
      ? await deps.withUserKeys((keys) => createDelivery(deps.chain(), deps.device, deps.signPublic, deps.noise, c.device, c.dhKey, keys, c.secret))
      : await createDelivery(deps.chain(), deps.device, deps.signPublic, deps.noise, c.device, c.dhKey, [], c.secret);
    await deps.api.mail(deps.token, { recipient: c.device, sender: deps.device, purpose: MAIL_PAIRING, epoch: 0, sealed: encodeDelivery(delivery) });
    return listed ? "redelivered" : "delivered";
  } finally {
    c.secret.fill(0);
  }
}

/** Give up on a candidate without adding it (its secret forgotten; the pairing is the new device's to close). */
export function abandonCandidate(c: Candidate): void {
  c.secret.fill(0);
}
