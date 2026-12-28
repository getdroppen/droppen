/*
 * The phone that opened a join code's link (`/join`, `features/cloud/join-page.tsx`):
 * from the code to a device of the account, with nothing typed on it.
 *
 * 1. Who is signed in here already ({@link whoIsHere}): a phone in this very
 *    account goes to the app, and one in another account stops, before the
 *    code is used.
 * 2. Look ({@link JoinPhone.look}): whose account it is, for the person to
 *    say yes to. Spends nothing.
 * 3. Join ({@link JoinPhone.join}), once the person said so: the code is used
 *    for a login session, which registers one new device — new whatever this
 *    browser was in the account before — and the account opens as after any
 *    sign-in: its chain fetched and verified from genesis.
 * 4. That chain's account key must be the one the code named: here, and again
 *    before any key is taken. Else it stops, and says not to go on. So it does
 *    where the chain conflicts with what this browser verified before, or does
 *    not verify.
 * 5. It pairs (`pairing.ts`) with the 8 digits the code's secret makes, which
 *    the device that showed the code has too and nobody types: a CPace run
 *    authenticates this phone's keys there, the person compares the check code
 *    both show, and the keys come in a delivery made with the run's secret.
 *
 * A step the network or the hub kept from finishing is taken up again where
 * it stood ({@link JoinPhone.again}). Once the check code is shown it goes on
 * by itself, offline or locked for as long as the wait is good for: the person
 * is at the other device, and may say yes meanwhile. Anything else ends the
 * join: a code is good once, so the way on is a new one from the device that
 * showed this. The browser is then what it was before Join, whatever step it
 * stopped at (`join-before.ts`); until Join, nothing of it changes. And the
 * hub is told: at once, or as soon as it is reached ({@link Errands}).
 *
 * Another page of the browser may sign in while the question is up or the
 * join is under way. Nobody chose to end that sign-in: the join takes the
 * place of what was there as the question was put (`SignInPlace`) or of
 * nothing, and stops ({@link JoinStop} `elsewhere`).
 */
import { ChainError, equal, forgetJoinCode, type JoinCode, joinPairingCode, joinToken, type KeyStore } from "@/lib/e2e";
import { AccountError, type AccountOptions, type CloudAccount, deviceFingerprint } from "./account";
import { mayResumeLife, SignedInElsewhere, SignInPlace } from "./account/life";
import { type AccountStorage, defaultStorage } from "./account-storage";
import { type HubApi, HubApiError, type HubSession, hubErrorKind, isNetworkError, loadSession } from "./api";
import { BeforeJoin, type JoinOpened } from "./join-before";
import { joinCodesOff, lookAtJoinCode, redeemJoinCode } from "./join-codes";
import { DELIVERY_TIMEOUT_MS, type PairingCause, PairingResponder, type ResponderDeps, type ResponderState } from "./pairing";
import { Errands, keepTrying, mayPass, type ThisPage, thisPage, worthSaying } from "./patience";

/** Opens this browser's account for `session`, as the page does (`cloud-app.tsx`); what a join asks besides, `AccountOptions` says. */
export type OpenForJoin = (session: HubSession, opts?: Pick<AccountOptions, "newDevice" | "opening" | "place">) => Promise<CloudAccount>;

/** Who the browser is signed in as when it opens a join link. */
export type Here =
  /** Nobody, or a sign-in to this account that never got in: the join goes on. `waiting`: that one's session, good still; it is left alone until this phone is in. */
  | { kind: "nobody"; waiting: HubSession | null }
  /** In the account the code is for, or in a state the app itself has a page for: on to the app. */
  | { kind: "app"; session: HubSession }
  /** Another account: `email`, if the hub said. */
  | { kind: "other"; account: CloudAccount; email: string | null };

/**
 * Who is signed in here. `code`'s fingerprint tells the account, not an
 * address the hub gives. A device the chain no longer has is wiped first
 * (`wipe`), as the app does. Rejects while the hub cannot be asked.
 */
export async function whoIsHere(deps: WhoIsHere): Promise<Here> {
  const kept = deps.kept === undefined ? loadSession() : deps.kept;
  const opened: CloudAccount[] = [];
  const open: OpenForJoin = async (session, opts) => {
    const account = await deps.open(session, opts);
    opened.push(account);
    return account;
  };
  const here = await whoKept({ ...deps, open }, kept);
  // Opening the kept sign-in may renew its session. Any other is of a page that signed in meanwhile: what was found is not of that one.
  const now = deps.kept === undefined ? loadSession()?.token : undefined;
  if (now === undefined || now === kept?.token || opened.some((account) => account.session.token === now)) return here;
  if (here.kind === "other") here.account.stopSession();
  return whoIsHere(deps);
}

export interface WhoIsHere {
  api: HubApi;
  store: KeyStore;
  code: JoinCode;
  open: OpenForJoin;
  wipe: (account: CloudAccount) => Promise<unknown>;
  storage?: AccountStorage;
  /** The sign-in the browser kept, if not to be read (tests). */
  kept?: HubSession | null;
}

async function whoKept(deps: WhoIsHere, kept: HubSession | null): Promise<Here> {
  const nobody: Here = { kind: "nobody", waiting: null };
  if (!kept) return nobody;
  if ((await mayResumeLife(deps.store, kept.account, deps.storage ?? defaultStorage())) === null) return nobody;
  let account: CloudAccount;
  try {
    account = await deps.open(kept);
  } catch (error) {
    // The kept sign-in is over: nobody.
    if ((error instanceof AccountError && error.kind === "refused") || (error instanceof HubApiError && error.status === 401 && hubErrorKind(error) !== "clockSkew")) return nobody;
    if (mayPass(error)) throw error;
    // Its keys would not open, its chain conflicts with what this browser verified, …: the app has the words.
    return { kind: "app", session: kept };
  }
  const session = { ...account.session };
  if (account.forked !== null) return left(account, { kind: "app", session });
  if (account.standing === "removed" || account.refusal === "deleted") {
    await deps.wipe(account);
    return nobody;
  }
  const same = await isAccountOf(account, deps.code);
  if (same && account.standing !== "absent") return left(account, { kind: "app", session });
  // Signed in, never added: a join registers a new device in its place. Not before the person says so: opening a link changes nothing.
  if (same || account.refusal) return left(account, { kind: "nobody", waiting: account.refusal ? null : session });
  const email = await account.api.me(session.token).then(
    (me) => me.email.address || null,
    () => null,
  );
  return { kind: "other", account, email };
}

function left<T>(account: CloudAccount, here: T): T {
  account.stopSession();
  return here;
}

/** Whether the chain `account` verified is of the account `code` names. */
async function isAccountOf(account: CloudAccount, code: JoinCode): Promise<boolean> {
  return account.chain !== null && account.forked === null && equal(await account.fingerprint(), code.accountFingerprint);
}

/** What keeps a step from finishing for now; it may be taken again ({@link JoinPhone.again}). */
export type JoinTrouble = { cause: "offline" | "unavailable" | "rate"; retryAfterMs?: number };

/** Why the join ended without this phone in the account. */
export type JoinStop =
  /** The code does not work (any more): the hub does not say which of the reasons it is. */
  | "invalid"
  /** The device that showed the code turned this phone away, or made another code. */
  | "cancelled"
  /** The account the hub showed is not the one the code names, or the keys that came do not check out against it. */
  | "mismatch"
  /** The hub takes no join codes (now). */
  | "off"
  /** Nobody confirmed this phone in time. */
  | "lapsed"
  /** The code is used and the join did not get through (the connection, most often). */
  | "unfinished"
  /** Another page of this browser signed in meanwhile, and that sign-in stays. The code is used up only if the join is {@link JoinPhone.spent}. */
  | "elsewhere"
  /** Refused for a reason with words of its own (`error`). */
  | "refused";

export type JoinPhoneState =
  | { kind: "looking"; trouble: JoinTrouble | null }
  | { kind: "ask"; email: string; trouble: JoinTrouble | null }
  | { kind: "joining"; trouble: JoinTrouble | null }
  /** Registered and paired up to the person's look: `fingerprint` is what both screens show. `trouble`: the hub is not reached for now; it waits on by itself. */
  | { kind: "check"; fingerprint: string; confirmed: boolean; trouble: JoinTrouble["cause"] | null }
  | { kind: "joined"; session: HubSession }
  | { kind: "stopped"; why: JoinStop; error?: unknown };

export interface JoinPhoneDeps {
  api: HubApi;
  code: JoinCode;
  /** The browser's key store, as {@link open} opens it. */
  store: KeyStore;
  open: OpenForJoin;
  storage?: AccountStorage;
  pollMs?: number;
  responder?: Partial<Pick<ResponderDeps, "chainRetries" | "deliveryTimeoutMs" | "now">>;
  putBackMs?: number;
  page?: ThisPage;
}

/** How long the end of a join waits, unsaid, for the browser to be put back: a moment, or as long as this where its key store does not answer. */
const PUT_BACK_MS = 3_000;

/** While the hub is not reached: between two tries to open the pairing, at most, and to tell it that the join is over — and for how long, after which it forgets such a device by itself. */
const RETRY_MS = 5_000;
/** Opened twice, the first one is gone, and the other device may be at it already: as the page is back, its answer has this long to be there. */
const SPARE_MS = 3_000;
const TELL_MS = 60_000;
const TELL_FOR_MS = 24 * 60 * 60_000;

/** What `error` is, if it may pass by itself ({@link mayPass}). */
function troubleOf(error: unknown): JoinTrouble | null {
  if (isNetworkError(error)) return { cause: "offline" };
  const kind = hubErrorKind(error);
  if (kind === "unavailable") return { cause: "unavailable" };
  if (kind === "rate") return { cause: "rate", retryAfterMs: (error as HubApiError).retryAfterMs };
  return null;
}

export class JoinPhone {
  state: JoinPhoneState = { kind: "looking", trouble: null };
  private readonly listeners = new Set<(s: JoinPhoneState) => void>();
  private busy = false;
  private stopped = false;
  /** On its way to `stopped`. */
  private ending = false;
  /** What this browser was signed in as when the question was put: all the join may take the place of. */
  private place: SignInPlace | null = null;
  private session: HubSession | null = null;
  private account: CloudAccount | null = null;
  private responder: PairingResponder | null = null;
  /** What this browser was as the person said Join: read before anything of it changes. */
  private before: BeforeJoin | null = null;
  /** Every account opened for this join, the ones that failed halfway too. */
  private readonly opened: JoinOpened[] = [];
  private expiry: ReturnType<typeof setTimeout> | null = null;
  /** The hub said it takes no codes while this phone waited. */
  private off = false;
  /** Aborted: this phone waits no more. */
  private readonly waiting = new AbortController();
  private readonly errands: Errands;

  constructor(private readonly deps: JoinPhoneDeps) {
    this.errands = new Errands({ everyMs: 1_000, mostMs: TELL_MS, forMs: TELL_FOR_MS, page: this.page });
  }

  private get page(): ThisPage {
    return this.deps.page ?? thisPage;
  }

  onState(fn: (s: JoinPhoneState) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private set(next: JoinPhoneState): void {
    if (this.stopped) return;
    this.state = next;
    for (const fn of [...this.listeners]) fn(next);
  }

  /** Whether the code gave this phone its sign-in: it is good for no other. */
  get spent(): boolean {
    return this.session !== null;
  }

  /** Whose account the code is for. Nothing is used. */
  look(): Promise<void> {
    return this.step(async () => {
      this.set({ kind: "looking", trouble: null });
      this.place ??= await SignInPlace.read(this.deps.store);
      const { email, expiresInMs } = await lookAtJoinCode(this.deps.api, await joinToken(this.deps.code));
      if (this.stopped) return;
      this.set({ kind: "ask", email, trouble: null });
      // Left lying, the code runs out: said as it does, not once Join is tapped.
      this.expiry = setTimeout(() => {
        if (this.state.kind === "ask" && !this.busy) void this.end("invalid");
      }, expiresInMs);
      (this.expiry as { unref?: () => void }).unref?.();
    });
  }

  /** The person said yes: use the code. Once, however often it is tapped. */
  join(): Promise<void> {
    if (this.state.kind !== "ask") return Promise.resolve();
    return this.step(() => this.goOn());
  }

  /** Take the step the hub or the network kept from finishing again. */
  again(): Promise<void> {
    if (this.state.kind === "looking") return this.look();
    if (this.state.kind === "joining") return this.step(() => this.goOn());
    return this.join();
  }

  /** The page went away: nothing more is asked or kept (the sign-in, if there is one, stays the browser's). */
  stop(): void {
    this.stopped = true;
    this.quiet();
    this.stopOpened();
    forgetJoinCode(this.deps.code);
  }

  private quiet(): void {
    if (this.expiry) clearTimeout(this.expiry);
    this.expiry = null;
    this.waiting.abort();
    this.responder?.stop();
    if (this.account) this.account.pairing = false;
  }

  /** One step at a time; what stops it is said, as trouble that may pass or as the end of the join. */
  private async step(work: () => Promise<void>): Promise<void> {
    if (this.busy || this.stopped || this.ending) return;
    this.busy = true;
    try {
      await work();
    } catch (error) {
      // The page went away with the step half done: nobody to tell, and the browser is put back all the same.
      await (this.stopped ? this.undo() : this.failed(error));
    } finally {
      this.busy = false;
    }
  }

  private async failed(error: unknown): Promise<void> {
    const trouble = troubleOf(error);
    if (trouble && (this.state.kind === "looking" || this.state.kind === "ask" || this.state.kind === "joining")) {
      console.warn("join: not finished yet:", error);
      return this.set({ ...this.state, trouble });
    }
    return this.end(this.whyOf(error), error);
  }

  private whyOf(error: unknown): JoinStop {
    if (error instanceof SignedInElsewhere) return "elsewhere";
    if (joinCodesOff(error)) return "off";
    // The hub's chain conflicts with the one this browser verified, or does not verify (one of a newer version is not judged).
    if ((error instanceof AccountError && error.kind === "fork") || (error instanceof ChainError && error.kind !== "version")) return "mismatch";
    if (!(error instanceof HubApiError)) return "refused";
    if (error.status === 404 && error.code === "join_code_invalid") return "invalid";
    // The link's secret made no token the hub takes: as good as a code that does not work.
    if (error.status === 400 && this.session === null) return "invalid";
    // Its one device was registered, and the answer never came.
    if (error.status === 409 && error.code === "join_code_used") return "unfinished";
    // The session the code gave is gone.
    if (error.status === 401 && this.session !== null && hubErrorKind(error) !== "clockSkew") return "cancelled";
    return "refused";
  }

  private async goOn(): Promise<void> {
    if (this.expiry) clearTimeout(this.expiry);
    this.expiry = null;
    this.set({ kind: "joining", trouble: null });
    // Before the code is used; and once more before anything is written (`place` below).
    if (await this.place?.taken(this.deps.store)) throw new SignedInElsewhere();
    if (this.stopped) return;
    this.session ??= await redeemJoinCode(this.deps.api, await joinToken(this.deps.code));
    // The page went away with the code used, from here on: undone, as where a step fails.
    if (this.stopped) return this.undo();
    this.before ??= await BeforeJoin.read(this.session.account, this.deps.store, this.storage);
    if (this.stopped) return this.undo();
    this.account ??= await this.register(this.session, this.before);
    if (this.stopped) return this.undo();
    const account = this.account;
    if (account.refusal) return this.end("cancelled");
    const [same, pairingCode, fingerprint] = await Promise.all([isAccountOf(account, this.deps.code), joinPairingCode(this.deps.code), deviceFingerprint(account.keys.signPublic, account.noiseKeys.publicKey)]);
    if (this.stopped) return this.undo();
    if (!same) return this.end("mismatch");
    this.pair(account, pairingCode, fingerprint);
  }

  private get storage(): AccountStorage {
    return this.deps.storage ?? defaultStorage();
  }

  /** This phone as a new device of the account. Taken again after a device was registered, it opens that one. */
  private async register(session: HubSession, before: BeforeJoin): Promise<CloudAccount> {
    try {
      return await this.deps.open(session, {
        newDevice: { insteadOf: before.device },
        place: this.place ?? undefined,
        opening: (account, life) => {
          this.opened.push({ account, life });
          // The page went away meanwhile: it stops with it.
          if (this.stopped) account.stopSession();
        },
      });
    } catch (error) {
      // Half open, it renews and follows nothing.
      this.stopOpened();
      throw error;
    }
  }

  private stopOpened(): void {
    for (const { account } of this.opened) account.stopSession();
  }

  private pair(account: CloudAccount, code: string, fingerprint: string): void {
    // Pairing mail is this page's while it waits.
    account.pairing = true;
    const off = account.onChange(() => {
      if (account.refusal || account.forked !== null) {
        off();
        void this.end(account.refusal ? "cancelled" : "mismatch");
      }
    });
    const { api } = account;
    const noted = <A extends unknown[], R>(call: (...args: A) => Promise<R>) => (...args: A): Promise<R> =>
      call(...args).catch((error: unknown) => {
        if (hubErrorKind(error) === "joinCodesOff") this.off = true;
        throw error;
      });
    const pollMs = this.deps.pollMs ?? 1000;
    /** What there is to say of the wait, under the check code: the same one all along. */
    const say = (more: Partial<Pick<Extract<JoinPhoneState, { kind: "check" }>, "confirmed" | "trouble">>) => {
      if (this.responder === responder && this.state.kind === "check") this.set({ ...this.state, ...more });
    };
    /** The check code is up: the pairing it is for is opened however long that takes, as long as one would be good for. */
    const openPairing = async (token: string, device: string): Promise<string> => {
      let misses = 0;
      let asked = 0;
      const id = await keepTrying(() => ((asked = Date.now()), api.openPairing(token, device)), {
        everyMs: pollMs,
        mostMs: RETRY_MS,
        forMs: DELIVERY_TIMEOUT_MS,
        page: this.page,
        spareMs: SPARE_MS,
        signal: this.waiting.signal,
        onMiss: (error) => worthSaying(++misses, asked) && say({ trouble: troubleOf(error)?.cause }),
      });
      say({ trouble: null });
      return id;
    };
    const responder = new PairingResponder({
      api: {
        mailbox: noted((token) => api.mailbox(token)),
        ackMail: noted((token, id) => api.ackMail(token, id)),
        openPairing: noted(openPairing),
        pairingMessages: noted((token, pairing, after, signal) => api.pairingMessages(token, pairing, after, signal)),
        postPairingMessage: noted((token, pairing, from, body) => api.postPairingMessage(token, pairing, from, body)),
        // The other device sees by it that this phone is gone, and it needs the sign-in that `logOut` ends: before that one, and by the page's own API, which outlives the account's.
        closePairing: (token, pairing) => this.errands.run(() => this.deps.api.closePairing(token, pairing)),
      },
      token: account.session.token,
      account: account.account,
      device: account.deviceId,
      signPublic: account.keys.signPublic,
      noise: account.noiseKeys,
      chain: async () => {
        // Another account's, served from here on, is a fork of the one checked against the code: `off` below ends the join.
        await account.sync();
        return account.chain;
      },
      storeUserKeys: (keys) => account.storeUserKeys(keys),
      code,
      pollMs,
      page: this.page,
      ...this.deps.responder,
    });
    this.responder = responder;
    this.set({ kind: "check", fingerprint, confirmed: false, trouble: null });
    responder.onTrouble((trouble) => say({ trouble }));
    responder.onState((s) => {
      if (this.responder !== responder || this.stopped) return;
      if (s.kind === "verifying") say({ confirmed: true });
      else if (s.kind === "paired") {
        off();
        account.pairing = false;
        const session = { ...account.session };
        this.stopOpened();
        forgetJoinCode(this.deps.code);
        this.set({ kind: "joined", session });
        // What this browser was signed in as, and an earlier try's: this phone is in, in their place.
        void this.logOut([this.before?.session?.token, ...this.opened.map((o) => o.account.session.token)].filter((token) => token !== session.token));
      } else if (s.kind === "failed") {
        off();
        void this.end(this.stopOf(account, s));
      }
    });
    responder.startCode().catch(() => undefined); // its failure is the responder's state
  }

  /** What a pairing that stopped means here. */
  private stopOf(account: CloudAccount, s: Extract<ResponderState, { kind: "failed" }>): JoinStop {
    if (s.reason === "badDelivery") return "mismatch";
    if (this.off) return "off";
    if (account.refusal) return "cancelled";
    const lapsed: readonly PairingCause[] = ["expired", "wrongCode"];
    return lapsed.includes(s.cause) ? "lapsed" : "unfinished";
  }

  /**
   * The join ends with this phone outside, at whatever step: the browser is
   * again what it was before Join, it is said why, and the sign-ins the code
   * gave it end at the hub. In that order: what the person does next, and
   * what the page asks, goes by what the browser keeps. Until it is said, the
   * page shows what it did, which already says that it waits.
   */
  private async end(why: JoinStop, error?: unknown): Promise<void> {
    if (this.stopped || this.ending || this.state.kind === "joined") return;
    this.ending = true;
    this.quiet();
    this.stopOpened();
    this.account = null;
    this.responder = null;
    let said = why;
    const back = (async () => {
      // A page that signs in ends the sign-in this one had made: whatever step that broke, it is why.
      if ((why === "unfinished" || why === "refused") && (await this.place?.taken(this.deps.store).catch(() => false))) said = "elsewhere";
      await this.putBack();
    })();
    let timer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([back, new Promise((late) => (timer = setTimeout(late, this.deps.putBackMs ?? PUT_BACK_MS)))]);
    clearTimeout(timer);
    if (error !== undefined) console.warn(`join: ${said}:`, error);
    this.set({ kind: "stopped", why: said, ...(error === undefined ? {} : { error }) });
    // Not used, it is still good: the page asks again.
    if (said !== "elsewhere" || this.spent) forgetJoinCode(this.deps.code);
    await this.logOutJoined();
  }

  private async undo(): Promise<void> {
    await this.putBack();
    await this.logOutJoined();
  }

  /** This browser as it was before Join. */
  private async putBack(): Promise<void> {
    await this.before?.putBack(this.opened).catch((e: unknown) => console.warn("join: this browser could not be put back as it was:", e));
  }

  /** End what the code gave this phone. */
  private logOutJoined(): Promise<void> {
    return this.logOut([this.session?.token, ...this.opened.map((o) => o.account.session.token)]);
  }

  /** End these sessions at the hub, or as soon as it can be reached. */
  private async logOut(tokens: (string | undefined)[]): Promise<void> {
    await Promise.all([...new Set(tokens)].map((token) => (token ? this.errands.run(() => this.deps.api.logout(token)) : undefined)));
  }
}
