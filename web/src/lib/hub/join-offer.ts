/*
 * The device that shows a join code (`features/cloud/phone-join.tsx`): from
 * making it to the phone that scanned it being in the account — or not.
 *
 *   make → (prove it is you) → waiting → scanned → confirm → added → (the phone is in)
 *
 * Every {@link POLL_MS}, and at once as the hub says a device registered, it
 * asks where the code stands (`GET /v1/join-codes/{id}`). Once a device
 * registered with it, this one runs CPace with that device's pairing and the
 * 8 digits the code's secret makes (`joinPairingCode`): what checks out are
 * the keys of a device that had the secret, whatever the hub serves. That is
 * whoever scanned the code, not yet the person's own phone. So nothing is
 * signed before the person compared the check code on both screens and said
 * they match ({@link JoinOffer.add}); then it is added as after any pairing
 * (`CloudAccount.pairDevice`).
 *
 * A phone that waits is mostly locked, and one that is locked says nothing. So
 * no silence of it ends anything before the time does: it is said that it does
 * not answer ({@link GONE_MS}), beside what to do. Where the hub no longer has
 * the pairing it opened, it stopped waiting, or the hub was restarted: that is
 * said for the person to look, and turns nobody away. A question the hub did
 * not answer says nothing of the phone at all. And signed in is not yet in:
 * that is said once the phone itself signed in with its keys, which the
 * account's devices tell (`arrive`).
 *
 * "Not mine" ({@link JoinOffer.reject}) takes back the code, the sign-in it
 * gave and the device that registered with it, in one call. A device that
 * could not prove it had the secret is turned away the same way, unasked.
 *
 * One code at a time: the hub ends the one before as another is made, in
 * whichever tab. Left before it settled ({@link JoinOffer.close}), the code is
 * taken back.
 *
 * A page left open asks for a while, not for good. Every step has an end of
 * its own ({@link Shown.untilMs}), by this page's clock where the hub cannot be
 * asked: the code's 5 minutes, {@link SCANNED_MS} for a phone that scanned it,
 * and {@link CONFIRM_MS} to compare the codes, after which the phone waits no
 * more — it is not to be added then, and the code is taken back. The hub is
 * asked less often while the page is hidden or no answer comes, and at once as
 * it is back; not at all while a request of the person's is out, nor once
 * "not mine" is theirs to try again. All in all a page left open for a night
 * makes at most 1,100 requests, 150 where nobody scans the code
 * (`test/join-offer-pace.test.ts` counts them).
 */
import { copy, forgetJoinCode, formatJoinCode, generateJoinCode, type JoinCode, joinPairingCode, joinToken, PairingError } from "@/lib/e2e";
import type { CloudAccount } from "./account";
import { onPageResume } from "@/lib/page-resume";
import { type HubApi, HubApiError, hubErrorKind, type PairingSummary, type Proof } from "./api";
import { appWebOrigin } from "./hosts";
import { JOIN_PATH } from "@/lib/join-boot";
import { type JoinCodeStatus, joinCodesOff, joinCodeStatus, makeJoinCode, noteJoinCodes, rejectJoinCode } from "./join-codes";
import type { JoinGuard, JoinHold } from "./join-guard";
import { freshLimit, type MeStore } from "./me";
import { abandonCandidate, type Candidate, CodeRun, DELIVERY_TIMEOUT_MS } from "./pairing";
import { heldFor, mayPass, Pauses } from "./patience";
import { DEVICES_KEY, type LimitHit, limitOf } from "./plan";

/** How often the hub is asked where the code stands. */
export const POLL_MS = 2_000;
/** A phone that took the code and is not here yet: after this long, another code is offered beside waiting on. */
export const SLOW_MS = 20_000;
/** A device that registered and whose check code is not here after this long: it is said not to answer. From then on it is asked after every {@link LATER_MS}. */
const GONE_MS = 60_000;
const LATER_MS = 6_000;
/** While the codes are compared, so many polls to one look whether the phone still waits (`look`). */
const LOOK_EVERY = 4;
/** Signed in, and not in after this long: what to do is said. It is asked after every {@link ARRIVE_MS} until then, every {@link LATE_MS} after, and past the phone's own wait only as the page is back. */
const ARRIVE_BY_MS = 60_000;
const ARRIVE_MS = 2_000;
const LATE_MS = 15_000;
/** So many polls missed in a row before it is said. */
const OFFLINE_AFTER = 2;
/** A page nobody looks at asks this many times less often. */
const HIDDEN_FACTOR = 8;
/** Between two asks the hub did not answer, at most: each miss doubles the wait. */
export const BACKOFF_MS = 15_000;
/** The same while a "not mine" waits for the hub to be back, which has no end of its own. */
export const REJECT_BACKOFF_MS = 5 * 60_000;
/** From a phone scanning the code to its check code: past what the sign-in the code gave it is good for at the hub. */
export const SCANNED_MS = 15 * 60_000;
/** Kept back of the phone's own wait, for adding it to be done in. */
const ADD_MARGIN_MS = 30_000;
/**
 * How long the person has to compare the codes: the phone waits
 * {@link DELIVERY_TIMEOUT_MS} for its keys, counted from when it answered the
 * run, and this from before the run began, so it is over first.
 */
export const CONFIRM_MS = DELIVERY_TIMEOUT_MS - ADD_MARGIN_MS;

export type JoinOfferState =
  | { kind: "idle" }
  | { kind: "making" }
  /** The last sign-in here is too long ago to show a code: the person proves who they are first. `error`: the last try's. */
  | { kind: "prove"; error: unknown }
  /** `link` is what the QR code says; `endsMs`: when it stops working, in this page's clock. */
  | { kind: "waiting"; link: string; endsMs: number; offline: boolean }
  /** Used by a phone, whose check code is not here yet. `gone`: it has not answered for a while. */
  | { kind: "scanned"; slow: boolean; gone: boolean; offline: boolean }
  /** The person's to decide. `left`: the phone may wait no more. `limit`, `error`: why adding it did not go through just now. */
  | { kind: "confirm"; fingerprint: string; left: boolean; limit: LimitHit | null; error: unknown }
  | { kind: "adding"; fingerprint: string }
  /** Signed into the account. `phone`: whether it has been heard of since, with its keys; `late`, not for a while. */
  | { kind: "added"; device: string; phone: "coming" | "late" | "in" }
  /** `offline`: the hub was not reached; tried once more as soon as it is. */
  | { kind: "rejecting"; offline: boolean }
  | { kind: "rejectFailed"; error: unknown }
  /** `unproved`: turned away unasked, it had not scanned this code. */
  | { kind: "rejected"; why: "notMine" | "unproved" }
  /** "Not mine", of a device that is in the account already: to be removed there. */
  | { kind: "inChain"; device: string | null }
  /** `lost`: the phone went away before it was done; `waited`: nobody answered, and it waits no more. */
  | { kind: "over"; why: "expired" | "replaced" | "lost" | "waited" }
  /** The hub takes no join codes, or no longer. */
  | { kind: "off" }
  | { kind: "failed"; error: unknown };

export interface JoinOfferDeps {
  account: Pick<CloudAccount, "account" | "api" | "session" | "fingerprint" | "pairDevice" | "chain">;
  link: { onControl(fn: (message: Record<string, unknown>) => void): () => void };
  me?: Pick<MeStore, "refresh" | "plan" | "soon" | "view"> | null;
  guard?: JoinGuard | null;
  pollMs?: number;
  slowMs?: number;
  goneMs?: number;
  confirmMs?: number;
  now?: () => number;
  /** The page: whether nobody looks at it, and told as somebody does again or the network is back (tests). */
  page?: { hidden(): boolean; onBack(fn: () => void): () => void };
}

const thisPage: NonNullable<JoinOfferDeps["page"]> = {
  hidden: () => (globalThis as { document?: { visibilityState?: string } }).document?.visibilityState === "hidden",
  onBack: onPageResume,
};

/** One code, from its making to its end. */
interface Shown {
  readonly code: JoinCode;
  readonly link: string;
  id: string;
  device: string | null;
  /** The pairing its device opened, and when it had not yet: the hub keeps it for {@link DELIVERY_TIMEOUT_MS} from some time after. */
  opened: string | null;
  notBeforeMs: number;
  /** Polls since the codes are there to compare. */
  polls: number;
  left: boolean;
  /** Set while its device's keys are being checked, and after. */
  run: CodeRun | null;
  pairing: boolean;
  candidate: Candidate | null;
  /** Ended: nothing more is asked about it. */
  over: AbortController;
  /** Asked and not answered, in a row; and how long the hub said to leave it alone. */
  misses: number;
  retryMs: number;
  slow: ReturnType<typeof setTimeout> | null;
  /** How much longer its device has to answer before it is said not to (`null`: not asked yet), and what stops the count ({@link JoinOffer.count}). */
  quietMs: number | null;
  halt: () => void;
  /** The waits between two asks for its keys. */
  pauses: Pauses;
  /** When the step it is at ends, in this page's clock, and the timer for it ({@link JoinOffer.overdue}). */
  untilMs: number;
  ends: ReturnType<typeof setTimeout> | null;
  hold: JoinHold | null;
  /** Being taken back: that says what becomes of its {@link hold}. */
  takenBack: boolean;
  /** Ends the wait before the next poll. */
  wake: () => void;
  /** Asked for while a poll was out: another follows at once. */
  again: boolean;
}

/** `ms` from now (`null`: no time of its own), or `signal` aborted, or what `early` is handed called: whichever comes first. */
function pause(ms: number | null, signal: AbortSignal, early?: (wake: () => void) => void): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const done = () => {
      if (timer !== null) clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    };
    const timer = ms === null ? null : setTimeout(done, ms);
    signal.addEventListener("abort", done);
    early?.(done);
  });
}

/** `every` ms, twice that after each miss in a row, up to `most`. */
const backedOff = (every: number, misses: number, most = BACKOFF_MS): number => Math.max(every, Math.min(most, every * 2 ** Math.min(misses, 30)));

export class JoinOffer {
  state: JoinOfferState = { kind: "idle" };
  private readonly listeners = new Set<(s: JoinOfferState) => void>();
  private shown: Shown | null = null;
  /** The code being made: kept across the proof the hub asks for, so its token is the one proved. */
  private fresh: JoinCode | null = null;
  private making = false;
  private closed = false;
  private readonly offs: (() => void)[];
  /** Whether the phone just added came in is being asked. */
  private arriving: { over: AbortController; wake: () => void } | null = null;
  private readonly page: NonNullable<JoinOfferDeps["page"]>;

  constructor(private readonly deps: JoinOfferDeps) {
    this.page = deps.page ?? thisPage;
    this.offs = [
      deps.link.onControl((message) => {
        if (message.t === "device_registered") this.askNow();
      }),
      this.page.onBack(() => this.askNow()),
    ];
  }

  /** The hub is asked at once: now, or as a question that is out is answered or fails. */
  private askNow(): void {
    this.arriving?.wake();
    if (!this.shown) return;
    this.shown.again = true;
    this.shown.wake();
    this.shown.pauses.wake();
  }

  onState(fn: (s: JoinOfferState) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private set(next: JoinOfferState): void {
    if (this.closed) return;
    this.state = next;
    for (const fn of [...this.listeners]) fn(next);
  }

  private now(): number {
    return (this.deps.now ?? Date.now)();
  }

  private get api(): HubApi {
    return this.deps.account.api;
  }

  private get token(): string {
    return this.deps.account.session.token;
  }

  // ---- the code ----

  /** Make a code, or another in its place; `proof` where the hub asked for one ({@link JoinOfferState} `prove`). */
  async start(proof?: Proof): Promise<void> {
    if (this.making || this.closed || this.state.kind === "adding") return;
    this.making = true;
    this.arriving?.over.abort();
    // One still open goes first: the new one ends it at the hub anyway, if it comes to be made.
    if (this.shown) this.takeBack(this.shown);
    this.settle();
    if (!proof) this.set({ kind: "making" });
    try {
      await this.make(proof);
    } finally {
      this.making = false;
      // The screen went away meanwhile: no proof or second try comes for it.
      if (this.closed) this.forgetFresh();
    }
  }

  private forgetFresh(): void {
    if (this.fresh) forgetJoinCode(this.fresh);
    this.fresh = null;
  }

  private async make(proof?: Proof): Promise<void> {
    // A token the hub has seen before (its answer to the first try was lost): made anew, once.
    for (let first = true; ; first = false) {
      try {
        this.fresh ??= generateJoinCode(await this.deps.account.fingerprint());
        const code = this.fresh;
        const { id, expiresInMs } = await makeJoinCode(this.api, this.token, await joinToken(code), proof);
        this.fresh = null;
        if (this.closed) {
          forgetJoinCode(code);
          return void rejectJoinCode(this.api, this.token, id).catch(() => undefined);
        }
        noteJoinCodes(this.deps.account.account, true, this.now());
        return this.show(code, id, expiresInMs);
      } catch (error) {
        const kind = hubErrorKind(error);
        if (kind === "exists") {
          this.forgetFresh();
          // A proof that got there with it stands for the next.
          proof = undefined;
          if (first) continue;
        }
        if (kind === "reauthRequired") return this.set({ kind: "prove", error: null });
        if (proof && !joinCodesOff(error)) return this.set({ kind: "prove", error });
        if (joinCodesOff(error)) {
          noteJoinCodes(this.deps.account.account, false, this.now());
          return this.set({ kind: "off" });
        }
        return this.set({ kind: "failed", error });
      }
    }
  }

  private show(code: JoinCode, id: string, expiresInMs: number): void {
    const shown: Shown = {
      code,
      link: `${appWebOrigin()}${JOIN_PATH}#${formatJoinCode(code)}`,
      id,
      device: null,
      opened: null,
      notBeforeMs: this.now(),
      polls: 0,
      left: false,
      run: null,
      pairing: false,
      candidate: null,
      over: new AbortController(),
      misses: 0,
      retryMs: 0,
      slow: null,
      quietMs: null,
      halt: () => undefined,
      pauses: new Pauses(),
      untilMs: Number.POSITIVE_INFINITY,
      ends: null,
      hold: this.deps.guard?.begin() ?? null,
      takenBack: false,
      wake: () => undefined,
      again: false,
    };
    shown.over.signal.addEventListener("abort", () => (shown.halt(), shown.pauses.end()));
    this.shown = shown;
    this.until(shown, expiresInMs);
    this.set({ kind: "waiting", link: shown.link, endsMs: shown.untilMs, offline: false });
    void this.follow(shown);
  }

  // ---- how long it goes on ----

  /** The step `shown` is at now ends in `ms`. */
  private until(shown: Shown, ms: number): void {
    shown.untilMs = this.now() + ms;
    if (shown.ends) clearTimeout(shown.ends);
    shown.ends = setTimeout(() => {
      // Not over by this page alone: the hub is asked at once.
      if (!this.overdue(shown)) shown.wake();
    }, ms);
    (shown.ends as { unref?: () => void }).unref?.();
  }

  /** Whether `shown`'s step is past its end ({@link until}) — and it ends then. Asked besides its timer, which a device asleep holds up. */
  private overdue(shown: Shown): boolean {
    if (shown.over.signal.aborted) return true;
    if (this.now() < shown.untilMs) return false;
    const why = ({ waiting: "expired", scanned: "lost", confirm: "waited" } as const)[this.state.kind as "waiting" | "scanned" | "confirm"];
    // Its own request decides, or the person. And a code runs out by the hub's clock, as long as the hub answers: a phone may have used it just before.
    if (why === undefined || (why === "expired" && shown.misses === 0)) return false;
    this.takeBack(shown);
    this.finish(shown, { kind: "over", why });
    return true;
  }

  /** How long until the hub is asked again; `null`: not by itself. */
  private waitMs(shown: Shown): number | null {
    const { state } = this;
    if (state.kind === "rejectFailed" || state.kind === "adding" || (state.kind === "rejecting" && !state.offline)) return null;
    const every = (state.kind === "scanned" && state.gone ? LATER_MS : (this.deps.pollMs ?? POLL_MS)) * (this.page.hidden() ? HIDDEN_FACTOR : 1);
    return Math.max(shown.retryMs, backedOff(every, shown.misses, state.kind === "rejecting" ? REJECT_BACKOFF_MS : BACKOFF_MS));
  }

  // ---- where it stands ----

  private async follow(shown: Shown): Promise<void> {
    const { signal } = shown.over;
    while (!signal.aborted) {
      if (!shown.again) await pause(this.waitMs(shown), signal, (wake) => (shown.wake = wake));
      shown.again = false;
      // Woken, and still not to be asked: it waits on.
      if (signal.aborted || this.waitMs(shown) === null) continue;
      await this.check(shown);
    }
  }

  /** Ask once, and go by the answer. */
  private async check(shown: Shown): Promise<void> {
    if (this.overdue(shown)) return;
    const covered = this.deps.guard?.asking() ?? [];
    const at = this.now();
    let status: JoinCodeStatus;
    try {
      status = await joinCodeStatus(this.api, this.token, shown.id);
    } catch (error) {
      if (shown.over.signal.aborted) return;
      shown.misses++;
      shown.retryMs = heldFor(error);
      if (shown.hold) this.deps.guard?.missed(shown.hold);
      this.missed(shown, error);
      return;
    }
    if (shown.over.signal.aborted) return;
    shown.misses = 0;
    shown.retryMs = 0;
    if (status.device !== null) shown.device = status.device;
    else shown.notBeforeMs = at;
    if (shown.hold) this.deps.guard?.answered(shown.hold, covered, status.device);
    this.stands(shown, status);
    if (this.state.kind === "confirm" && !shown.over.signal.aborted && ++shown.polls % LOOK_EVERY === 0) await this.look(shown);
  }

  /**
   * Whether the hub says that the phone's pairing is gone. Not where it does
   * not say, nor once the pairing may have lapsed by itself, which a phone that
   * has answered pays no heed to.
   */
  private async left(shown: Shown): Promise<boolean> {
    const sure = this.now() < shown.notBeforeMs + DELIVERY_TIMEOUT_MS;
    if (shown.left || !sure) return shown.left;
    try {
      return (await this.api.pairings(this.token)).every((p) => p.id !== shown.opened);
    } catch (error) {
      console.warn("join code: not known whether the phone still waits:", error);
      return false;
    }
  }

  /** While the codes are compared: say so if the phone may wait no more. */
  private async look(shown: Shown): Promise<void> {
    if (shown.left || !(await this.left(shown))) return;
    if (shown.over.signal.aborted || this.state.kind !== "confirm") return;
    shown.left = true;
    if (shown.device !== null && this.deps.account.chain?.deviceRecord(shown.device)) {
      // In the account: by a try from here whose answer was lost, and it went on with its keys; or by another device, whose doing it is.
      return this.state.error !== null ? this.added(shown, shown.device) : this.finish(shown, { kind: "inChain", device: shown.device });
    }
    this.set({ ...this.state, left: true });
  }

  private stands(shown: Shown, status: JoinCodeStatus): void {
    const { state } = this;
    // Its own request decides.
    if (state.kind === "adding" || (state.kind === "rejecting" && !state.offline)) return;
    if (state.kind === "rejecting" || state.kind === "rejectFailed") {
      // Over at the hub, by this very request or otherwise: what the code gave is gone with it.
      if (status.state === "rejected" || status.state === "void" || status.state === "expired") return this.finish(shown, { kind: "rejected", why: "notMine" });
      // The hub is back: "not mine" once more. After that it is the person's to ask for.
      if (state.kind === "rejecting") void this.turnAway(shown, "notMine", true);
      return;
    }
    switch (status.state) {
      case "waiting":
        if (state.kind !== "waiting") return;
        // None left, and not over at the hub yet: asked on at the usual pace.
        if (status.expiresInMs) this.until(shown, status.expiresInMs);
        return this.set({ ...state, endsMs: shown.untilMs, offline: false });
      case "redeemed":
        return this.scanned(shown);
      case "registered":
        this.scanned(shown);
        if (!shown.pairing && status.device !== null) void this.pair(shown, status.device);
        return;
      case "rejected":
        return this.finish(shown, { kind: "rejected", why: "notMine" });
      case "void":
        return this.finish(shown, { kind: "over", why: "replaced" });
      case "expired":
        return this.finish(shown, { kind: "over", why: "expired" });
    }
  }

  private missed(shown: Shown, error: unknown): void {
    if (joinCodesOff(error)) {
      // The code's row is gone (a hub that knew it a moment ago): as good as run out.
      if (error instanceof HubApiError && error.status === 404) return this.finish(shown, { kind: "over", why: "expired" }, false);
      return this.switchedOff(shown);
    }
    const { state } = this;
    if (!mayPass(error)) {
      if (state.kind === "waiting" || state.kind === "scanned") this.finish(shown, { kind: "failed", error });
      return;
    }
    if (this.overdue(shown)) return;
    if (shown.misses < OFFLINE_AFTER || (state.kind !== "waiting" && state.kind !== "scanned")) return;
    shown.halt();
    this.set({ ...state, offline: true });
  }

  /**
   * The time its device has to answer in goes on, until {@link Shown.halt}:
   * it is said not to answer once that is up. It stands still while this
   * device does not reach the hub, for then nothing is known of the other.
   */
  private count(shown: Shown): void {
    if (shown.quietMs === null) return;
    const left = shown.quietMs;
    const from = this.now();
    const timer = setTimeout(() => {
      if (this.shown === shown && this.state.kind === "scanned") this.set({ ...this.state, slow: true, gone: true });
    }, left);
    (timer as { unref?: () => void }).unref?.();
    shown.halt = () => {
      clearTimeout(timer);
      shown.quietMs = Math.max(0, left - Math.max(0, this.now() - from));
      shown.halt = () => undefined;
    };
  }

  private switchedOff(shown: Shown): void {
    noteJoinCodes(this.deps.account.account, false, this.now());
    this.finish(shown, { kind: "off" });
  }

  private scanned(shown: Shown): void {
    const { state } = this;
    if (state.kind === "scanned") {
      if (!state.offline) return;
      this.set({ ...state, offline: false });
      if (!state.gone) this.count(shown);
      return shown.pauses.wake();
    }
    if (state.kind !== "waiting") return;
    this.until(shown, SCANNED_MS);
    this.set({ kind: "scanned", slow: false, gone: false, offline: false });
    shown.slow = setTimeout(() => {
      if (this.shown === shown && this.state.kind === "scanned") this.set({ ...this.state, slow: true });
    }, this.deps.slowMs ?? SLOW_MS);
    (shown.slow as { unref?: () => void }).unref?.();
  }

  // ---- the phone's keys ----

  /** Check, with the secret, that `device` had the code, and take its keys as it proved them. */
  private async pair(shown: Shown, device: string): Promise<void> {
    shown.pairing = true;
    const { signal } = shown.over;
    /** The device answered the run: what fails now is what it answered. */
    let answered = false;
    const { api } = this;
    // The phone is locked, or will never come: which of them is not known. It is said, and waited for until this step's own time is up.
    shown.quietMs = this.deps.goneMs ?? GONE_MS;
    this.count(shown);
    /** Between two asks after it: longer once it was said not to answer. */
    const spare = () => (this.state.kind === "scanned" && this.state.gone ? LATER_MS : 0);
    /** Between two asks: none once this is over, and less as the page is back. */
    const rest = async (ms: number, held = 0) => {
      signal.throwIfAborted();
      await shown.pauses.pause(ms, held);
      signal.throwIfAborted();
    };
    try {
      const pairing = await this.pairingOf(device, signal, (misses, held) => rest(Math.max(spare(), backedOff(this.deps.pollMs ?? 1000, misses)), held));
      shown.opened = pairing.id;
      // The device takes one run only: a request that did not get through is sent again, not the run given up.
      const steady = async <T>(call: () => Promise<T>): Promise<T> => {
        for (let misses = 0; ; misses++) {
          try {
            return await call();
          } catch (error) {
            if (signal.aborted || !mayPass(error)) throw error;
            await rest(backedOff(this.deps.pollMs ?? 1000, misses), heldFor(error));
          }
        }
      };
      // The phone waits for its keys from when it answered: no earlier than the last time it had not.
      let since = this.now();
      const run = new CodeRun({
        api: {
          postPairingMessage: (...args) => steady(() => api.postPairingMessage(...args)),
          pairingMessages: async (...args) => {
            if (!answered && spare() > 0) await rest(spare());
            signal.throwIfAborted();
            const at = this.now();
            const messages = await steady(() => api.pairingMessages(...args));
            answered ||= messages.some((m) => m.from === "responder");
            if (!answered) since = at;
            return messages;
          },
        },
        token: this.token,
        account: this.deps.account.account,
        timeoutMs: SCANNED_MS,
        ...(this.deps.pollMs === undefined ? {} : { pollMs: this.deps.pollMs }),
      });
      shown.run = run;
      const candidate = await run.start(pairing, await joinPairingCode(shown.code));
      if (signal.aborted) return abandonCandidate(candidate);
      shown.candidate = candidate;
      if (this.state.kind !== "scanned") return;
      this.until(shown, since + (this.deps.confirmMs ?? CONFIRM_MS) - this.now());
      this.set({ kind: "confirm", fingerprint: candidate.fingerprint, left: false, limit: null, error: null });
    } catch (error) {
      if (signal.aborted) return;
      console.warn("join code: the phone's keys did not come:", error);
      if (answered && error instanceof PairingError) return this.turnAway(shown, "unproved");
      // Its pairing is gone: it was turned away, or another code made, elsewhere — the hub says which — or the phone closed it.
      await this.check(shown);
      if (signal.aborted || this.state.kind !== "scanned") return;
      if (joinCodesOff(error) && !(error instanceof HubApiError && error.status === 404)) return this.switchedOff(shown);
      if (error instanceof PairingError || (error instanceof HubApiError && error.status === 404)) {
        this.takeBack(shown);
        return this.finish(shown, { kind: "over", why: "lost" });
      }
      this.takeBack(shown);
      this.finish(shown, { kind: "failed", error });
    } finally {
      shown.halt();
    }
  }

  /** The pairing `device` opened: it does so right after it registered, once it has verified the account's chain. */
  private async pairingOf(device: string, signal: AbortSignal, rest: (misses: number, held: number) => Promise<void>): Promise<PairingSummary> {
    for (let misses = 0; ; ) {
      let held = 0;
      try {
        const found = (await this.api.pairings(this.token)).find((p) => p.device === device);
        if (found) return found;
        misses = 0;
      } catch (error) {
        if (signal.aborted || !mayPass(error)) throw error;
        misses++;
        held = heldFor(error);
      }
      await rest(misses, held);
    }
  }

  // ---- the person's answer ----

  /** "They match": sign the phone into the account, and send it its keys. */
  async add(): Promise<void> {
    const { shown, state } = this;
    const candidate = shown?.candidate;
    // Past its time, the phone is gone: it is not signed in then, however late the click.
    if (!shown || !candidate || state.kind !== "confirm" || this.overdue(shown)) return;
    const { fingerprint } = state;
    this.set({ kind: "adding", fingerprint });
    const again = (why: { limit?: LimitHit; error?: unknown }) => {
      if (this.closed) {
        // Nobody is left to try: it waits like any device that registered, and is said as one.
        return this.settle(shown);
      }
      this.set({ kind: "confirm", fingerprint, left: shown.left, limit: why.limit ?? null, error: why.error ?? null });
      // What the hub said of the code meanwhile was let pass.
      if (!this.overdue(shown)) shown.wake();
    };
    try {
      if (!this.deps.account.chain?.deviceRecord(candidate.device)) {
        const hit = await freshLimit(this.deps.me, DEVICES_KEY, (error) => console.warn("cloud: /v1/me before adding a phone:", error));
        if (hit) return again({ limit: hit });
        // Gone, and nobody said so yet: the person looks at the phone once more before it is signed in. One the hub does not tell of is no reason: adding it says what is wrong, if anything is.
        if (!shown.left && (await this.left(shown))) {
          shown.left = true;
          return again({});
        }
        // The hub took its time to say so.
        if (this.now() >= shown.untilMs) return again({});
      }
      // A copy: the secret it is handed is zeroed, and this may have to be done again.
      const taken = shown.run?.take(candidate) ?? candidate;
      await this.deps.account.pairDevice({ ...taken, secret: copy(candidate.secret) }, { admin: true });
    } catch (error) {
      const hit = limitOf(error);
      return again(hit ? { limit: hit } : { error });
    }
    this.added(shown, candidate.device);
  }

  private added(shown: Shown, device: string): void {
    this.finish(shown, { kind: "added", device, phone: "coming" });
    if (this.closed) return this.deps.me?.soon();
    void this.arrive(device);
  }

  /**
   * Until the phone is in: it signed in to `/v1/client`, which a page does
   * once it holds the account's keys, and which the hub notes on the device's
   * row. Anything it does before leaves none there.
   */
  private async arrive(device: string): Promise<void> {
    const over = new AbortController();
    const arriving = { over, wake: () => {} };
    this.arriving = arriving;
    const from = this.now();
    for (let misses = 0; !over.signal.aborted; ) {
      let held = 0;
      try {
        if (await this.arrived(device)) return this.set({ kind: "added", device, phone: "in" });
        misses = 0;
      } catch (error) {
        misses++;
        held = heldFor(error);
        console.warn("join code: not known yet whether the phone is in:", error);
      }
      if (over.signal.aborted) return;
      const waited = this.now() - from;
      const late = waited >= ARRIVE_BY_MS;
      // Not where the hub did not say so just now: it may be this device that is offline.
      if (late && misses === 0 && this.state.kind === "added" && this.state.phone === "coming") this.set({ ...this.state, phone: "late" });
      const every = (late ? LATE_MS : Math.min(this.deps.pollMs ?? ARRIVE_MS, ARRIVE_BY_MS - waited)) * (this.page.hidden() ? HIDDEN_FACTOR : 1);
      await pause(waited >= DELIVERY_TIMEOUT_MS ? null : Math.max(held, backedOff(every, misses)), over.signal, (wake) => (arriving.wake = wake));
    }
  }

  private async arrived(device: string): Promise<boolean> {
    const { me } = this.deps;
    if (me) await me.refresh();
    const view = me ? me.view : await this.api.me(this.token);
    const row = view?.devices.find((d) => d.id === device);
    return row !== undefined && (row.online === true || row.lastSeenMs !== null);
  }

  /** "Not mine", or not wanted after all. */
  async reject(): Promise<void> {
    const { shown, state } = this;
    if (!shown || state.kind === "adding" || state.kind === "rejecting") return;
    return this.turnAway(shown, "notMine");
  }

  /** `again`: the try that follows one the network kept from the hub. */
  private async turnAway(shown: Shown, why: "notMine" | "unproved", again = false): Promise<void> {
    shown.run?.end();
    if (shown.candidate) abandonCandidate(shown.candidate);
    shown.candidate = null;
    this.set({ kind: "rejecting", offline: false });
    try {
      await rejectJoinCode(this.api, this.token, shown.id);
    } catch (error) {
      if (shown.over.signal.aborted) return;
      if (error instanceof HubApiError && error.status === 409 && error.code === "in_chain") return this.finish(shown, { kind: "inChain", device: shown.device });
      if (hubErrorKind(error) === "joinCodesOff") return this.switchedOff(shown);
      // Offline: the poll goes on, less and less often, and its first answer tries once more (`stands`).
      if (!again && mayPass(error)) {
        shown.misses = Math.max(shown.misses, 1);
        this.set({ kind: "rejecting", offline: true });
        return shown.wake();
      }
      return this.set({ kind: "rejectFailed", error });
    }
    if (shown.over.signal.aborted) return;
    this.finish(shown, { kind: "rejected", why });
    this.deps.me?.soon();
  }

  /** End the code at the hub, nobody waiting to hear of it. Its device is settled once that is done, not before. */
  private takeBack(shown: Shown): void {
    const { id, hold } = shown;
    const { guard } = this.deps;
    shown.takenBack = true;
    if (hold) guard?.leave(hold);
    rejectJoinCode(this.api, this.token, id).then(
      () => hold && guard?.end(hold, true),
      (error: unknown) => {
        const inChain = error instanceof HubApiError && error.status === 409 && error.code === "in_chain";
        if (hold) guard?.end(hold, inChain);
        if (!inChain) return console.warn("join code: not taken back:", error);
        // Added from another device while this page waited: "nothing was added" would not be true.
        if (this.state.kind === "over" && !this.shown) this.set({ kind: "inChain", device: shown.device });
      },
    );
  }

  // ---- its end ----

  /** `settled`: its device is in the account, or the hub said the code is over, which ends the device with it ({@link JoinGuard.end}). */
  private finish(shown: Shown, next: JoinOfferState, settled = next.kind === "added" || next.kind === "inChain" || next.kind === "rejected" || next.kind === "over"): void {
    this.settle(shown, settled);
    this.set(next);
  }

  /** Nothing more is asked about the code, and its secret is forgotten. */
  private settle(shown = this.shown, settled = false): void {
    if (!shown) return;
    shown.over.abort();
    shown.run?.end();
    if (shown.slow) clearTimeout(shown.slow);
    if (shown.ends) clearTimeout(shown.ends);
    if (shown.candidate) abandonCandidate(shown.candidate);
    shown.candidate = null;
    forgetJoinCode(shown.code);
    if (this.shown === shown) this.shown = null;
    // One being taken back is settled by how that goes.
    if (shown.hold && !shown.takenBack) this.deps.guard?.end(shown.hold, settled);
  }

  /** The screen went away. A code still open is taken back; a phone being added is. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.arriving?.over.abort();
    for (const off of this.offs) off();
    this.listeners.clear();
    if (!this.making) this.forgetFresh();
    const { shown, state } = this;
    if (!shown || state.kind === "adding") return;
    this.takeBack(shown);
    this.settle(shown);
  }
}
