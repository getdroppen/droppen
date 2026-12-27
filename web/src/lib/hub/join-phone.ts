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
 *    before any key is taken. Else it stops, and says not to go on.
 * 5. It pairs (`pairing.ts`) with the 8 digits the code's secret makes, which
 *    the device that showed the code has too and nobody types: a CPace run
 *    authenticates this phone's keys there, the person compares the check code
 *    both show, and the keys come in a delivery made with the run's secret.
 *
 * A step the network or the hub kept from finishing is taken up again where
 * it stood ({@link JoinPhone.again}). Anything else ends the join: a code is
 * good once, so the way on is a new one from the device that showed this.
 */
import { equal, forgetJoinCode, type JoinCode, joinPairingCode, joinToken, type KeyStore } from "@/lib/e2e";
import { AccountError, type CloudAccount, deviceFingerprint } from "./account";
import { mayResumeLife } from "./account/life";
import { type AccountStorage, defaultStorage, deviceKey, deviceSignKey, forgetDeviceIdIn, readFrom, writeTo } from "./account-storage";
import { type HubApi, HubApiError, type HubSession, hubErrorKind, isNetworkError, loadSession } from "./api";
import { joinCodesOff, lookAtJoinCode, redeemJoinCode } from "./join-codes";
import { type PairingCause, PairingResponder, type ResponderDeps, type ResponderState } from "./pairing";

/** Opens this browser's account for `session`, as the page does (`cloud-app.tsx`); `newDevice`: `OpenAccountOptions.newDevice`. */
export type OpenForJoin = (session: HubSession, opts?: { newDevice?: boolean }) => Promise<CloudAccount>;

/** Who the browser is signed in as when it opens a join link. */
export type Here =
  /** Nobody, or a sign-in to this account that never got in: the join goes on. */
  | { kind: "nobody" }
  /** In the account the code is for, or in a state the app itself has a page for: on to the app. */
  | { kind: "app"; session: HubSession }
  /** Another account: `email`, if the hub said. */
  | { kind: "other"; account: CloudAccount; email: string | null };

/**
 * Who is signed in here. `code`'s fingerprint tells the account, not an
 * address the hub gives. A device the chain no longer has is wiped first
 * (`wipe`), as the app does. Rejects while the hub cannot be asked.
 */
export async function whoIsHere(deps: {
  api: HubApi;
  store: KeyStore;
  code: JoinCode;
  open: OpenForJoin;
  wipe: (account: CloudAccount) => Promise<unknown>;
  storage?: AccountStorage;
  kept?: HubSession | null;
}): Promise<Here> {
  const kept = deps.kept === undefined ? loadSession() : deps.kept;
  if (!kept) return { kind: "nobody" };
  if ((await mayResumeLife(deps.store, kept.account, deps.storage ?? defaultStorage())) === null) return { kind: "nobody" };
  let account: CloudAccount;
  try {
    account = await deps.open(kept);
  } catch (error) {
    // The kept sign-in is over: nobody.
    if ((error instanceof AccountError && error.kind === "refused") || (error instanceof HubApiError && error.status === 401 && hubErrorKind(error) !== "clockSkew")) return { kind: "nobody" };
    if (passing(error)) throw error;
    // Its keys would not open, its chain conflicts with what this browser verified, …: the app has the words.
    return { kind: "app", session: kept };
  }
  const session = { ...account.session };
  if (account.forked !== null) return left(account, { kind: "app", session });
  if (account.standing === "removed" || account.refusal === "deleted") {
    await deps.wipe(account);
    return { kind: "nobody" };
  }
  const same = await isAccountOf(account, deps.code);
  if (same && account.standing !== "absent") return left(account, { kind: "app", session });
  if (same || account.refusal) {
    // Signed in, never added: this join registers a new device in its place.
    account.stopSession();
    await account.api.logout(session.token).catch(() => undefined);
    return { kind: "nobody" };
  }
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
  /** Refused for a reason with words of its own (`error`). */
  | "refused";

export type JoinPhoneState =
  | { kind: "looking"; trouble: JoinTrouble | null }
  | { kind: "ask"; email: string; trouble: JoinTrouble | null }
  | { kind: "joining"; trouble: JoinTrouble | null }
  /** Registered and paired up to the person's look: `fingerprint` is what both screens show. */
  | { kind: "check"; fingerprint: string; confirmed: boolean }
  | { kind: "joined"; session: HubSession }
  | { kind: "stopped"; why: JoinStop; error?: unknown };

export interface JoinPhoneDeps {
  api: HubApi;
  code: JoinCode;
  open: OpenForJoin;
  /** End the browser's sign-in as `account`, which joined nothing. */
  release: (account: CloudAccount) => Promise<unknown>;
  storage?: AccountStorage;
  pollMs?: number;
  responder?: Partial<Pick<ResponderDeps, "chainRetries" | "deliveryTimeoutMs" | "now">>;
}

/** Whether `error` may pass by itself: the hub was not reached, is unwell, or holds this phone back for a while. */
function passing(error: unknown): boolean {
  return troubleOf(error) !== null;
}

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
  private session: HubSession | null = null;
  private account: CloudAccount | null = null;
  private responder: PairingResponder | null = null;
  /** The device this browser was in the account before the join, and the key it registered with, read as the code is used. */
  private before: { device: string | null; signKey: string | null } | null = null;
  private expiry: ReturnType<typeof setTimeout> | null = null;
  /** The hub said it takes no codes while this phone waited. */
  private off = false;

  constructor(private readonly deps: JoinPhoneDeps) {}

  onState(fn: (s: JoinPhoneState) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private set(next: JoinPhoneState): void {
    if (this.stopped) return;
    this.state = next;
    for (const fn of [...this.listeners]) fn(next);
  }

  /** Whose account the code is for. Nothing is used. */
  look(): Promise<void> {
    return this.step(async () => {
      this.set({ kind: "looking", trouble: null });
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
    this.account?.stopSession();
    forgetJoinCode(this.deps.code);
  }

  private quiet(): void {
    if (this.expiry) clearTimeout(this.expiry);
    this.expiry = null;
    this.responder?.stop();
    if (this.account) this.account.pairing = false;
  }

  /** One step at a time; what stops it is said, as trouble that may pass or as the end of the join. */
  private async step(work: () => Promise<void>): Promise<void> {
    if (this.busy || this.stopped) return;
    this.busy = true;
    try {
      await work();
    } catch (error) {
      if (!this.stopped) await this.failed(error);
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
    if (joinCodesOff(error)) return "off";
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
    this.session ??= await redeemJoinCode(this.deps.api, await joinToken(this.deps.code));
    if (this.stopped) return;
    this.account ??= await this.register(this.session);
    // Opened after the page went away: it stops with it.
    if (this.stopped) return this.account.stopSession();
    const account = this.account;
    if (account.refusal) return this.end("cancelled");
    if (!(await isAccountOf(account, this.deps.code))) return this.end("mismatch");
    this.pair(account, await joinPairingCode(this.deps.code), await deviceFingerprint(account.keys.signPublic, account.noiseKeys.publicKey));
  }

  /** This phone as a new device of the account. Taken again after a device was registered, it opens that one. */
  private register(session: HubSession): Promise<CloudAccount> {
    const storage = this.deps.storage ?? defaultStorage();
    const now = readFrom(storage, deviceKey(session.account));
    this.before ??= { device: now, signKey: readFrom(storage, deviceSignKey(session.account)) };
    return this.deps.open(session, { newDevice: now === this.before.device });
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
        if (error instanceof HubApiError && error.code === "join_codes_off") this.off = true;
        throw error;
      });
    const responder = new PairingResponder({
      api: {
        mailbox: noted((token) => api.mailbox(token)),
        ackMail: noted((token, id) => api.ackMail(token, id)),
        openPairing: noted((token, device) => api.openPairing(token, device)),
        pairingMessages: noted((token, pairing, after, signal) => api.pairingMessages(token, pairing, after, signal)),
        postPairingMessage: noted((token, pairing, from, body) => api.postPairingMessage(token, pairing, from, body)),
        closePairing: noted((token, pairing) => api.closePairing(token, pairing)),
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
      pollMs: this.deps.pollMs ?? 1000,
      ...this.deps.responder,
    });
    this.responder = responder;
    this.set({ kind: "check", fingerprint, confirmed: false });
    responder.onState((s) => {
      if (this.responder !== responder || this.stopped) return;
      if (s.kind === "verifying") this.set({ kind: "check", fingerprint, confirmed: true });
      else if (s.kind === "paired") {
        off();
        account.pairing = false;
        const session = { ...account.session };
        account.stopSession();
        forgetJoinCode(this.deps.code);
        this.set({ kind: "joined", session });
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

  /** The device registered for this join is none of the browser's: it is again the one it was, if any. */
  private forget(account: CloudAccount): void {
    const storage = this.deps.storage ?? defaultStorage();
    const { before } = this;
    if (!before || before.device === account.deviceId) return;
    forgetDeviceIdIn(storage, account.account, account.deviceId);
    if (before.device === null) return;
    writeTo(storage, deviceKey(account.account), before.device);
    if (before.signKey !== null) writeTo(storage, deviceSignKey(account.account), before.signKey);
  }

  /** The join ends with this phone outside: the sign-in the code gave it is let go of, and then it is said why. */
  private async end(why: JoinStop, error?: unknown): Promise<void> {
    if (this.stopped || this.state.kind === "stopped" || this.state.kind === "joined") return;
    this.quiet();
    const { account, session } = this;
    this.account = null;
    this.responder = null;
    if (error !== undefined) console.warn(`join: ${why}:`, error);
    this.set({ kind: "stopped", why, ...(error === undefined ? {} : { error }) });
    forgetJoinCode(this.deps.code);
    if (account) this.forget(account);
    if (account) await this.deps.release(account).catch((e: unknown) => console.warn("join: could not end the sign-in:", e));
    else if (session) await this.deps.api.logout(session.token).catch(() => undefined);
  }
}
