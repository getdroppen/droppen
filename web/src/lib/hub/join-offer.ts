/*
 * The device that shows a join code (`features/cloud/phone-join.tsx`): from
 * making it to the phone that scanned it being in the account — or not.
 *
 *   make → (prove it is you) → waiting → scanned → confirm → added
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
 * "Not mine" ({@link JoinOffer.reject}) takes back the code, the sign-in it
 * gave and the device that registered with it, in one call. A device that
 * could not prove it had the secret is turned away the same way, unasked.
 *
 * One code at a time: the hub ends the one before as another is made, in
 * whichever tab. Left before it settled ({@link JoinOffer.close}), the code is
 * taken back.
 */
import { copy, forgetJoinCode, formatJoinCode, generateJoinCode, type JoinCode, joinPairingCode, joinToken, PairingError } from "@/lib/e2e";
import type { CloudAccount } from "./account";
import { type HubApi, HubApiError, hubErrorKind, isNetworkError, type PairingSummary, type Proof } from "./api";
import { appWebOrigin } from "./hosts";
import { JOIN_PATH } from "@/lib/join-boot";
import { type JoinCodeStatus, joinCodesOff, joinCodeStatus, makeJoinCode, noteJoinCodes, rejectJoinCode } from "./join-codes";
import type { JoinGuard } from "./join-guard";
import { freshLimit, type MeStore } from "./me";
import { abandonCandidate, type Candidate, CodeRun } from "./pairing";
import { DEVICES_KEY, type LimitHit, limitOf } from "./plan";

/** How often the hub is asked where the code stands. */
export const POLL_MS = 2_000;
/** A phone that took the code and is not here yet: after this long, another code is offered beside waiting on. */
export const SLOW_MS = 20_000;
/** How long the pairing of a device that registered is looked for, and its answer waited for: past it, the phone went away. */
const GONE_MS = 60_000;
/** So many polls missed in a row before it is said. */
const OFFLINE_AFTER = 2;

export type JoinOfferState =
  | { kind: "idle" }
  | { kind: "making" }
  /** The last sign-in here is too long ago to show a code: the person proves who they are first. `error`: the last try's. */
  | { kind: "prove"; error: unknown }
  /** `link` is what the QR code says; `endsMs`: when it stops working, in this page's clock. */
  | { kind: "waiting"; link: string; endsMs: number; offline: boolean }
  /** Used by a phone, whose check code is not here yet. */
  | { kind: "scanned"; slow: boolean; offline: boolean }
  /** The person's to decide. `limit`, `error`: why adding it did not go through just now. */
  | { kind: "confirm"; fingerprint: string; limit: LimitHit | null; error: unknown }
  | { kind: "adding"; fingerprint: string }
  | { kind: "added"; device: string }
  /** `offline`: the hub was not reached; tried once more as soon as it is. */
  | { kind: "rejecting"; offline: boolean }
  | { kind: "rejectFailed"; error: unknown }
  /** `unproved`: turned away unasked, it had not scanned this code. */
  | { kind: "rejected"; why: "notMine" | "unproved" }
  /** "Not mine", of a device that is in the account already: to be removed there. */
  | { kind: "inChain"; device: string | null }
  /** `lost`: the phone went away before it was done. */
  | { kind: "over"; why: "expired" | "replaced" | "lost" }
  /** The hub takes no join codes, or no longer. */
  | { kind: "off" }
  | { kind: "failed"; error: unknown };

export interface JoinOfferDeps {
  account: Pick<CloudAccount, "account" | "api" | "session" | "fingerprint" | "pairDevice" | "chain">;
  link: { onControl(fn: (message: Record<string, unknown>) => void): () => void };
  me?: Pick<MeStore, "refresh" | "plan" | "soon"> | null;
  guard?: JoinGuard | null;
  pollMs?: number;
  slowMs?: number;
  goneMs?: number;
  now?: () => number;
}

/** One code, from its making to its end. */
interface Shown {
  readonly code: JoinCode;
  readonly link: string;
  id: string;
  device: string | null;
  /** Set while its device's keys are being checked, and after. */
  run: CodeRun | null;
  pairing: boolean;
  candidate: Candidate | null;
  /** Ended: nothing more is asked about it. */
  over: AbortController;
  misses: number;
  slow: ReturnType<typeof setTimeout> | null;
  /** Ends the wait before the next poll. */
  wake: () => void;
  /** Asked for while a poll was out: another follows at once. */
  again: boolean;
}

/** The phone went away: no pairing of its device came, or no answer in it. */
class PhoneGone extends Error {
  constructor() {
    super("the phone went away before it was done");
    this.name = "PhoneGone";
  }
}

function passing(error: unknown): boolean {
  const kind = hubErrorKind(error);
  return isNetworkError(error) || kind === "unavailable" || kind === "rate";
}

const waitOf = (error: unknown): number => (error instanceof HubApiError ? (error.retryAfterMs ?? 0) : 0);

function pause(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal.addEventListener("abort", done);
  });
}

export class JoinOffer {
  state: JoinOfferState = { kind: "idle" };
  private readonly listeners = new Set<(s: JoinOfferState) => void>();
  private shown: Shown | null = null;
  /** The code being made: kept across the proof the hub asks for, so its token is the one proved. */
  private fresh: JoinCode | null = null;
  private making = false;
  private closed = false;
  private readonly offControl: () => void;

  constructor(private readonly deps: JoinOfferDeps) {
    this.offControl = deps.link.onControl((message) => {
      if (message.t !== "device_registered" || !this.shown) return;
      this.shown.again = true;
      this.shown.wake();
    });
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
    // One still open goes first: the new one ends it at the hub anyway, if it comes to be made.
    if (this.shown) this.takeBack(this.shown);
    this.settle();
    if (!proof) this.set({ kind: "making" });
    try {
      await this.make(proof);
    } finally {
      this.making = false;
    }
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
          this.fresh = null;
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
      run: null,
      pairing: false,
      candidate: null,
      over: new AbortController(),
      misses: 0,
      slow: null,
      wake: () => undefined,
      again: false,
    };
    this.shown = shown;
    this.deps.guard?.begin();
    this.set({ kind: "waiting", link: shown.link, endsMs: this.now() + expiresInMs, offline: false });
    void this.follow(shown);
  }

  // ---- where it stands ----

  private async follow(shown: Shown): Promise<void> {
    const { signal } = shown.over;
    let wait = this.deps.pollMs ?? POLL_MS;
    while (!signal.aborted) {
      if (!shown.again) {
        await new Promise<void>((resolve) => {
          shown.wake = resolve;
          void pause(wait, signal).then(resolve);
        });
        if (signal.aborted) return;
      }
      shown.again = false;
      wait = Math.max(this.deps.pollMs ?? POLL_MS, await this.check(shown));
    }
  }

  /** Ask once, and go by the answer; how long the hub wants to be left alone. */
  private async check(shown: Shown): Promise<number> {
    const covered = this.deps.guard?.asking() ?? [];
    let status: JoinCodeStatus;
    try {
      status = await joinCodeStatus(this.api, this.token, shown.id);
    } catch (error) {
      if (shown.over.signal.aborted) return 0;
      this.deps.guard?.missed();
      this.missed(shown, error);
      return waitOf(error);
    }
    if (shown.over.signal.aborted) return 0;
    shown.misses = 0;
    if (status.device !== null) shown.device = status.device;
    this.deps.guard?.answered(covered, status.device);
    this.stands(shown, status);
    return 0;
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
        if (state.kind === "waiting") this.set({ ...state, endsMs: this.now() + (status.expiresInMs ?? 0), offline: false });
        return;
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
      if (error instanceof HubApiError && error.status === 404) return this.finish(shown, { kind: "over", why: "expired" });
      return this.switchedOff(shown);
    }
    const { state } = this;
    if (!passing(error)) {
      if (state.kind === "waiting" || state.kind === "scanned") this.finish(shown, { kind: "failed", error });
      return;
    }
    if (++shown.misses >= OFFLINE_AFTER && (state.kind === "waiting" || state.kind === "scanned")) this.set({ ...state, offline: true });
  }

  private switchedOff(shown: Shown): void {
    noteJoinCodes(this.deps.account.account, false, this.now());
    this.finish(shown, { kind: "off" });
  }

  private scanned(shown: Shown): void {
    const { state } = this;
    if (state.kind === "scanned") {
      if (state.offline) this.set({ ...state, offline: false });
      return;
    }
    if (state.kind !== "waiting") return;
    this.set({ kind: "scanned", slow: false, offline: false });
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
    try {
      const pairing = await this.pairingOf(shown, device);
      // The device takes one run only: a request that did not get through is sent again, not the run given up.
      const steady = async <T>(call: () => Promise<T>): Promise<T> => {
        for (;;) {
          try {
            return await call();
          } catch (error) {
            if (signal.aborted || !passing(error)) throw error;
            await pause(Math.max(this.deps.pollMs ?? 1000, waitOf(error)), signal);
          }
        }
      };
      const run = new CodeRun({
        api: {
          postPairingMessage: (...args) => steady(() => api.postPairingMessage(...args)),
          pairingMessages: async (...args) => {
            const messages = await steady(() => api.pairingMessages(...args));
            answered ||= messages.some((m) => m.from === "responder");
            return messages;
          },
        },
        token: this.token,
        account: this.deps.account.account,
        timeoutMs: this.deps.goneMs ?? GONE_MS,
        ...(this.deps.pollMs === undefined ? {} : { pollMs: this.deps.pollMs }),
      });
      shown.run = run;
      const candidate = await run.start(pairing, await joinPairingCode(shown.code));
      if (signal.aborted) return abandonCandidate(candidate);
      shown.candidate = candidate;
      if (this.state.kind === "scanned") this.set({ kind: "confirm", fingerprint: candidate.fingerprint, limit: null, error: null });
    } catch (error) {
      if (signal.aborted) return;
      console.warn("join code: the phone's keys did not come:", error);
      if (answered && error instanceof PairingError) return this.turnAway(shown, "unproved");
      // Its pairing is gone: it was turned away, or another code made, elsewhere — the hub says which — or the phone closed it.
      await this.check(shown);
      if (signal.aborted || this.state.kind !== "scanned") return;
      if (joinCodesOff(error) && !(error instanceof HubApiError && error.status === 404)) return this.switchedOff(shown);
      if (error instanceof PairingError || error instanceof PhoneGone || (error instanceof HubApiError && error.status === 404)) {
        this.takeBack(shown);
        return this.finish(shown, { kind: "over", why: "lost" });
      }
      this.takeBack(shown);
      this.finish(shown, { kind: "failed", error });
    }
  }

  /** The pairing `device` opened: it does so right after it registered, once it has verified the account's chain. */
  private async pairingOf(shown: Shown, device: string): Promise<PairingSummary> {
    const { signal } = shown.over;
    const every = this.deps.pollMs ?? 1000;
    for (let waited = 0; ; waited += every) {
      try {
        const found = (await this.api.pairings(this.token)).find((p) => p.device === device);
        if (found) return found;
        if (waited >= (this.deps.goneMs ?? GONE_MS)) throw new PhoneGone();
      } catch (error) {
        if (signal.aborted || !passing(error)) throw error;
        await pause(waitOf(error), signal);
      }
      await pause(every, signal);
      signal.throwIfAborted();
    }
  }

  // ---- the person's answer ----

  /** "They match": sign the phone into the account, and send it its keys. */
  async add(): Promise<void> {
    const { shown, state } = this;
    const candidate = shown?.candidate;
    if (!shown || !candidate || state.kind !== "confirm") return;
    const { fingerprint } = state;
    this.set({ kind: "adding", fingerprint });
    const again = (why: { limit?: LimitHit; error?: unknown }) => {
      if (this.closed) {
        // Nobody is left to try: it waits like any device that registered, and is said as one.
        this.settle(shown);
        return this.deps.guard?.end(candidate.device);
      }
      this.set({ kind: "confirm", fingerprint, limit: why.limit ?? null, error: why.error ?? null });
      // What the hub said of the code meanwhile was let pass.
      shown.wake();
    };
    try {
      if (!this.deps.account.chain?.deviceRecord(candidate.device)) {
        const hit = await freshLimit(this.deps.me, DEVICES_KEY, (error) => console.warn("cloud: /v1/me before adding a phone:", error));
        if (hit) return again({ limit: hit });
      }
      // A copy: the secret it is handed is zeroed, and this may have to be done again.
      const taken = shown.run?.take(candidate) ?? candidate;
      await this.deps.account.pairDevice({ ...taken, secret: copy(candidate.secret) }, { admin: true });
    } catch (error) {
      const hit = limitOf(error);
      return again(hit ? { limit: hit } : { error });
    }
    this.finish(shown, { kind: "added", device: candidate.device });
    this.deps.me?.soon();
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
      if (error instanceof HubApiError && error.code === "join_codes_off") return this.switchedOff(shown);
      // Offline: the poll goes on, and its first answer tries once more (`stands`).
      if (!again && passing(error)) return this.set({ kind: "rejecting", offline: true });
      return this.set({ kind: "rejectFailed", error });
    }
    if (shown.over.signal.aborted) return;
    this.finish(shown, { kind: "rejected", why });
    this.deps.me?.soon();
  }

  /** End the code at the hub, nobody waiting to hear of it. */
  private takeBack(shown: Shown): void {
    const { device, id } = shown;
    const { guard } = this.deps;
    rejectJoinCode(this.api, this.token, id).catch((error: unknown) => {
      console.warn("join code: not taken back:", error);
      guard?.end(device);
    });
  }

  // ---- its end ----

  private finish(shown: Shown, next: JoinOfferState): void {
    this.settle(shown);
    this.set(next);
  }

  /** Nothing more is asked about the code, and its secret is forgotten. */
  private settle(shown = this.shown): void {
    if (!shown) return;
    shown.over.abort();
    shown.run?.end();
    if (shown.slow) clearTimeout(shown.slow);
    if (shown.candidate) abandonCandidate(shown.candidate);
    shown.candidate = null;
    forgetJoinCode(shown.code);
    if (this.shown === shown) this.shown = null;
    this.deps.guard?.end();
  }

  /** The screen went away. A code still open is taken back; a phone being added is. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.offControl();
    this.listeners.clear();
    if (this.fresh && !this.making) forgetJoinCode(this.fresh);
    const { shown, state } = this;
    if (!shown || state.kind === "adding") return;
    this.takeBack(shown);
    this.settle(shown);
  }
}
