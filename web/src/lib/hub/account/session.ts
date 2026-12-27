/*
 * Device registration, account opening and session lifecycle for `CloudAccount`:
 * loading/registering device keys, re-registering unjoined devices whose code
 * window lapsed, minting sessions by signing hub challenges, retrying once on
 * 401, scheduling periodic renewals while a page is open, and handling hub
 * refusals (`CloudAccount` documents the methods it hands to these).
 */
import { type ChainState, type DeviceKeys, DeviceKeysUnreadable, hex, type KeyStore, loadDeviceKeys, signHubLogin } from "@/lib/e2e";
import { CODE_PAIRING_WINDOW_MS, type HubApi, type HubApiError, hubErrorKind, type HubSession } from "../api";
import { ClockSkewBackoff, clockSkewInfoFromError, isClockSkewError, noteAccountClockSkew } from "../clock-skew";
import {
  type AccountStorage,
  afreshKey,
  defaultStorage,
  deviceKey,
  deviceSignKey,
  forgetDeviceIdIn,
  forgetIn,
  lostDeviceKey,
  lostWhyKey,
  readFrom,
  REGISTER_AFRESH_MARGIN_MS,
  writeTo,
} from "../account-storage";
import type { Keyring } from "../keyring";
import type { AccountBasics, AccountNote } from "./basics";
import { type Refusal, refusalOf, type Standing } from "./devices";
import { AccountError, KeysUnreadableError } from "./errors";
import { AccountStopped, assertLive, type Gate, gatedStorage } from "./gate";
import { AccountLife, defaultLifeHints, endLife, type LifeHints, mayResumeLife, resumeLife, SignedInElsewhere, type SignInPlace, startLife } from "./life";
import { RENEW_MARGIN_MS, RENEW_RETRY_MS, SECOND_REFUSAL_MS } from "./limits";

/** What device session management reads of the account beyond its basics. */
export interface AccountSessionDeps {
  api: HubApi;
  /** The account's gate (`gate.ts`): once it stopped, no session is taken, kept or renewed, and its stop ends the renewing. */
  life?: Gate;
  /** Whether the browser is still in the account's sign-in, read now (`AccountLife.current`): asked before a renewal is sent and before one lands. */
  signedIn?: () => Promise<boolean>;
  session: HubSession;
  keys: DeviceKeys;
  origin: string;
  deviceSignNote: AccountNote;
  onSession?: (session: HubSession) => void;
  getRefusal(): Refusal | null;
  setRefusalValue(refusal: Refusal): void;
  onKeepFresh(): void;
  onStop(): void;
  now?: () => number;
  random?: () => number;
}

export class AccountSession {
  private renewing: Promise<void> | null = null;
  private renewTimer: ReturnType<typeof setTimeout> | null = null;
  private keepFreshFlag = false;
  private lastRenewal: { token: string; atMs: number } | null = null;
  private readonly clockSkewBackoff = new ClockSkewBackoff();
  private skewUntilMs = 0;
  private lastSkewError: HubApiError | null = null;

  constructor(
    private readonly basics: AccountBasics,
    private readonly deps: AccountSessionDeps,
  ) {
    // However the account stops (`CloudAccount.stopSession`, a sign-out's or a wipe's `life.end()`), its renewing stops with it.
    deps.life?.signal.addEventListener("abort", () => this.stopSession(), { once: true });
  }

  private get stopped(): boolean {
    return this.deps.life?.stopped === true;
  }

  get keepFresh(): boolean {
    return this.keepFreshFlag;
  }

  sessionExpiring(now = Date.now()): boolean {
    return !this.deps.session.token || this.deps.session.expiresMs - now < RENEW_MARGIN_MS;
  }

  /** Whether this device registered so long ago that it may no longer open a numeric-code pairing. */
  async codeWindowLapsed(): Promise<boolean> {
    try {
      const view = await this.deps.api.me(this.deps.session.token);
      const created = view.devices.find((d) => d.id === this.basics.deviceId)?.createdMs ?? null;
      return created !== null && Date.now() >= created + CODE_PAIRING_WINDOW_MS - REGISTER_AFRESH_MARGIN_MS;
    } catch (error) {
      console.warn("cloud account: could not read when this device registered:", error);
      return false;
    }
  }

  renewSession(): Promise<void> {
    this.renewing ??= (async () => {
      try {
        // Another page signed the browser out or in again since: no session for this one (it stops: `AccountLife`).
        if (this.deps.signedIn && !(await this.deps.signedIn())) throw new AccountStopped();
        const nonce = await this.deps.api.sessionChallenge(this.basics.account, this.basics.deviceId);
        const timeMs = Date.now();
        const signature = await signHubLogin(
          { role: "deviceSession", account: this.basics.account, id: this.basics.deviceId, hub: this.deps.origin, nonce, timeMs },
          this.deps.keys.sign.privateKey,
        );
        const fresh = await this.deps.api.deviceSession({ account: this.basics.account, device: this.basics.deviceId, timeMs, nonce, signature });
        // An account that stopped while this was on its way — or whose sign-in another page ended meanwhile — takes
        // nothing of it: not kept, not handed to a request to send again.
        if (this.deps.signedIn && !(await this.deps.signedIn())) throw new AccountStopped();
        if (this.deps.life) assertLive(this.deps.life);
        Object.assign(this.deps.session, fresh);
        this.resetClockSkew();
        // The hub took these keys' signature for this id: they are the ones it was registered with.
        if (this.deps.deviceSignNote.read() === null) this.deps.deviceSignNote.write(hex(this.deps.keys.signPublic));
        this.deps.onSession?.({ ...this.deps.session });
        this.schedule();
      } catch (error) {
        if (isClockSkewError(error)) {
          noteAccountClockSkew(this.basics.account, clockSkewInfoFromError(error, (this.deps.now ?? Date.now)()));
        }
        throw error;
      }
    })().finally(() => {
      this.renewing = null;
    });
    return this.renewing;
  }

  resetClockSkew(): void {
    this.clockSkewBackoff.reset();
    this.skewUntilMs = 0;
    this.lastSkewError = null;
    noteAccountClockSkew(this.basics.account, null);
  }

  async renewAfter401(stale: string): Promise<string | null> {
    // Stopped: the 401 stands, and nothing is sent again.
    if (this.deps.getRefusal() || this.stopped) return null;
    if (this.renewing) {
      let skewErr: HubApiError | null = null;
      await this.renewing.catch((error: unknown) => {
        if (isClockSkewError(error)) skewErr = error;
      });
      if (skewErr) throw skewErr;
      return this.deps.getRefusal() || this.stopped ? null : this.deps.session.token || null;
    }
    const now = (this.deps.now ?? Date.now)();
    if (stale !== this.deps.session.token && this.deps.session.token && !this.sessionExpiring(now)) return this.deps.session.token;
    if (this.lastSkewError && now < this.skewUntilMs) throw this.lastSkewError;
    if (this.lastRenewal && this.lastRenewal.token === stale && now - this.lastRenewal.atMs < SECOND_REFUSAL_MS) {
      this.setRefusal("denied");
      return null;
    }
    try {
      await this.renewSession();
    } catch (error) {
      if (isClockSkewError(error)) {
        this.lastSkewError = error;
        this.skewUntilMs = (this.deps.now ?? Date.now)() + this.clockSkewBackoff.nextDelayMs(this.deps.random);
        throw error;
      }
      const refused = refusalOf(error);
      if (refused) this.setRefusal(refused);
      return null;
    }
    if (this.stopped) return null;
    this.lastRenewal = { token: this.deps.session.token, atMs: (this.deps.now ?? Date.now)() };
    return this.deps.session.token;
  }

  setRefusal(refusal: Refusal): void {
    if (this.deps.getRefusal()) return;
    this.deps.setRefusalValue(refusal);
    this.keepFreshFlag = false;
    if (this.renewTimer) clearTimeout(this.renewTimer);
    this.renewTimer = null;
    this.basics.emit();
  }

  keepSessionFresh(): void {
    if (this.stopped) return;
    this.keepFreshFlag = true;
    this.schedule();
    this.deps.onKeepFresh();
  }

  stopSession(): void {
    this.keepFreshFlag = false;
    if (this.renewTimer) clearTimeout(this.renewTimer);
    this.renewTimer = null;
    this.resetClockSkew();
    this.deps.onStop();
  }

  private schedule(delayMs?: number): void {
    if (this.renewTimer) clearTimeout(this.renewTimer);
    this.renewTimer = null;
    if (!this.keepFreshFlag || this.deps.getRefusal() || this.stopped) return;
    const wait = delayMs ?? Math.max(1000, this.deps.session.expiresMs - Date.now() - RENEW_MARGIN_MS);
    // Long sessions are looked at again every six hours (timers cap at ~24.8 days).
    this.renewTimer = setTimeout(
      () => {
        this.renewTimer = null;
        if (!this.sessionExpiring()) return this.schedule();
        this.renewSession().catch((error: unknown) => {
          const refused = refusalOf(error);
          if (refused) this.setRefusal(refused);
          else if (isClockSkewError(error)) {
            const delay = this.clockSkewBackoff.nextDelayMs(this.deps.random);
            this.lastSkewError = error;
            this.skewUntilMs = (this.deps.now ?? Date.now)() + delay;
            this.schedule(delay);
          } else this.schedule(RENEW_RETRY_MS);
        });
      },
      Math.min(wait, 6 * 60 * 60 * 1000),
    );
    (this.renewTimer as { unref?: () => void }).unref?.();
  }
}

/** The narrow surface of `CloudAccount` that {@link openAccount} drives while opening it. */
export interface OpenableAccount {
  readonly account: string;
  readonly deviceId: string;
  readonly session: HubSession;
  readonly keys: DeviceKeys;
  readonly keyring: Keyring;
  readonly renewer: (stale: string) => Promise<string | null>;
  readonly chain: ChainState | null;
  readonly standing: Standing;
  readonly pinned: boolean;
  refusal: Refusal | null;
  lostDevice: string | null;
  lostWhy: string | null;
  renewSession(): Promise<void>;
  sync(): Promise<number>;
  setRefusal(refusal: Refusal): void;
  confirmRemoval(loginToken: string): Promise<boolean>;
  stopSession(): void;
  settle(): Promise<void>;
}

/** Options read by {@link openAccount}. */
export interface OpenAccountOptions {
  /** Where the device id and acknowledgements are kept (`localStorage`), and older pages' pin and seen record (read, never deleted). */
  storage?: AccountStorage;
  /**
   * Device keys that are stored but will not open are replaced, and this
   * browser signs in as a new device: what a person chooses on the "could not
   * open its keys" screen. Never on its own.
   */
  replaceUnreadableKeys?: boolean;
  /**
   * What the sign-in may take the place of (a sign-in link's: it may come long
   * after the person chose it). With somebody else signed in here by then it
   * fails with `SignedInElsewhere`, and what they signed in with stays as it
   * is. Not given, it takes the place of whatever is there.
   */
  place?: SignInPlace;
  /** The waits between reads of a key store that did not give the device keys (`DEVICE_KEYS_RETRY_MS`; tests). */
  keyReadRetryMs?: readonly number[];
  /**
   * The login session registers one new device and no other, whatever this
   * browser was in the account before (a join code's: `join-phone.ts`).
   * `insteadOf`: the device it was then, if any, which goes along as the one
   * the new one takes the place of (`replaces`); any other id noted here is
   * the new one, registered by an earlier try.
   */
  newDevice?: { insteadOf: string | null };
  /** Handed the account as it is made, before the hub is asked anything for it, and the sign-in it opens into: opening may fail after, and whoever asked for it has it to stop and undo (`join-before.ts`). */
  opening?: (account: OpenableAccount, life: AccountLife) => void;
  /** Where the account hears that another page may have ended its sign-in (`AccountLife`; `null`: none). Defaults to the browser's, with `localStorage`. */
  lifeHints?: LifeHints | null;
}

/**
 * Open this browser's device for `session`'s account (`CloudAccount.open`),
 * re-registering an unjoined device afresh at most once per sign-in when the
 * hub dropped it, its code window lapsed, or the user asked to sign in again.
 * The account is handed the sign-in it opens into ({@link AccountLife}); a
 * kept session the browser is not signed in under any more is refused.
 */
export async function openAccount<T extends OpenableAccount>(
  api: HubApi,
  session: HubSession,
  store: KeyStore,
  opts: OpenAccountOptions,
  create: (own: HubSession, id: string, keys: DeviceKeys, storage: AccountStorage, life: AccountLife) => { account: T; session: AccountSession },
  mayRegisterAfresh = !opts.newDevice,
): Promise<T> {
  const storage = opts.storage ?? defaultStorage();
  const loginToken = session.device ? null : session.token;
  // A kept session of a browser signed out or wiped since, or signed in to another account, goes no further:
  // no device id is noted, no key read or made, nothing said lost for it (`life.ts`).
  const signedOut = () => new AccountError("refused", "sign in again: this browser was signed out after it kept that session");
  const kept = loginToken ? null : await mayResumeLife(store, session.account, storage);
  if (!loginToken && !kept) throw signedOut();
  // Asked before anything is made or noted here, again before a device registered afresh is noted, and for good as the sign-in is written (`startLife`).
  const placeFree = async () => {
    if (await opts.place?.taken(store)) throw new SignedInElsewhere();
  };
  await placeFree();
  // A sign-in for a place is written as soon as the hub registered this browser, before the device is noted: a page
  // that signs in to this account in between goes by the note, and would go on as the device of a sign-in that gives
  // way to its own. If this page is gone in between, the browser is the device it was, or none, which the next sign-in registers.
  let claimed: string | null = null;
  let id = readFrom(storage, deviceKey(session.account));
  if (!id && session.device) {
    id = session.device;
    writeTo(storage, deviceKey(session.account), id);
  }
  // Keys that are stored but would not open are left as they are, and so is
  // the device id: never a new device on a read that may yet work.
  let loaded: Awaited<ReturnType<typeof loadDeviceKeys>>;
  try {
    loaded = await loadDeviceKeys(store, { expected: id !== null, replaceUnreadable: opts.replaceUnreadableKeys, retryMs: opts.keyReadRetryMs });
  } catch (error) {
    if (!(error instanceof DeviceKeysUnreadable)) throw error;
    console.warn(`cloud account: ${error.message}; ${id ?? "this browser"} keeps them as they are`);
    throw new KeysUnreadableError(error.reason, error.message);
  }
  const { keys, created } = loaded;
  const signKey = hex(keys.signPublic);
  // Keys made just now (the store held none), or not the ones this id was
  // registered with: the hub refuses every signature they make for it, for
  // good. Sign in as a new device instead, and keep the old id to say what
  // was lost.
  const registeredWith = readFrom(storage, deviceSignKey(session.account));
  if (id && (created || (registeredWith !== null && registeredWith !== signKey))) {
    const why = created ? (loaded.instead ?? "new keys were made") : "the keys this browser holds are not the ones it was registered with";
    console.warn(`cloud account: this browser no longer holds the keys of ${id} (${why}); it signs in as a new device`);
    writeTo(storage, lostDeviceKey(session.account), id);
    writeTo(storage, lostWhyKey(session.account), why);
    forgetDeviceIdIn(storage, session.account, id);
    id = null;
  }
  // A new device in the place of the one this browser was, which goes only now: a registration refused leaves the browser what it was.
  if (loginToken && id !== null && id === opts.newDevice?.insteadOf) {
    const fresh = await api.registerDevice(loginToken, keys.signPublic, keys.dhPublic, { replaces: id });
    if (opts.place) claimed = await startLife(store, session.account, storage, opts.place);
    forgetDeviceIdIn(storage, session.account, id);
    id = fresh;
    writeTo(storage, deviceKey(session.account), id);
    writeTo(storage, deviceSignKey(session.account), signKey);
  }
  if (!id) {
    if (!loginToken) {
      // The sign-in the session was kept under ends with it, for every page of it (no other made since): it holds
      // no device this browser can be any more.
      if (kept?.id) await endLife(store, { id: kept.id, account: session.account }, storage).catch(() => undefined);
      throw new AccountError("refused", "sign in again: this browser is not a device of the account yet");
    }
    // The device whose keys this browser lost, if it did: the one that adds this one offers to remove it (`replaces`).
    id = await api.registerDevice(loginToken, keys.signPublic, keys.dhPublic, { replaces: readFrom(storage, lostDeviceKey(session.account)) });
    if (opts.place) claimed = await startLife(store, session.account, storage, opts.place);
    writeTo(storage, deviceKey(session.account), id);
    writeTo(storage, deviceSignKey(session.account), signKey);
  }
  // The sign-in this page opens into (`life.ts`), for good: a new one for a password sign-in; or the one a kept
  // session was kept under — made now only in a browser that never had one (an upgrade), and only when the session
  // names this device, whose keys opened (new keys made just now registered a new device above, which takes a password).
  const lifeId = claimed ?? (loginToken ? await startLife(store, session.account, storage, opts.place) : await resumeLife(store, session.account, storage, session.device === id));
  if (lifeId === null) throw signedOut();
  const own: HubSession = session.device === id ? { ...session } : { account: session.account, token: "", expiresMs: 0, device: id };
  const life = new AccountLife(lifeId, session.account, store, storage, opts.lifeHints === undefined ? defaultLifeHints(storage) : opts.lifeHints);
  const { account, session: sessionFlow } = create(own, id, keys, storage, life);
  opts.opening?.(account, life);
  // What the account opened notes from here on: nothing once it stopped (a device registered afresh in its stead notes its own).
  const notes = gatedStorage(storage, life);
  account.lostDevice = readFrom(storage, lostDeviceKey(session.account));
  account.lostWhy = account.lostDevice ? readFrom(storage, lostWhyKey(session.account)) : null;
  api.renew = account.renewer;
  const unjoined = () => account.chain !== null && account.standing === "absent";
  const registerAfresh = async (orStay = false): Promise<T | null> => {
    if (!loginToken) return null;
    let freshId: string;
    try {
      freshId = await api.registerDevice(loginToken, account.keys.signPublic, account.keys.dhPublic, { replaces: account.lostDevice });
    } catch (error) {
      if (!orStay) throw error;
      console.warn(`cloud account: could not register this browser afresh, it stays ${account.deviceId}:`, error);
      return null;
    }
    console.info(`cloud account: ${account.deviceId} never joined the chain and can no longer pair by code: this browser is ${freshId} now`);
    const stale = account.session.token;
    account.stopSession();
    if (stale && stale !== loginToken) await api.logout(stale).catch(() => undefined);
    await placeFree();
    forgetDeviceIdIn(storage, account.account, account.deviceId);
    writeTo(storage, deviceKey(account.account), freshId);
    writeTo(storage, deviceSignKey(account.account), hex(account.keys.signPublic));
    // Its keys open (it signed the registration): nothing is replaced on this second open.
    return openAccount(api, session, store, { ...opts, replaceUnreadableKeys: false }, create, false);
  };
  try {
    if (sessionFlow.sessionExpiring()) await account.renewSession();
    await account.sync();
    sessionFlow.resetClockSkew();
  } catch (error) {
    const refused = account.refusal ?? refusalOf(error);
    // A phone joining by a code just now has its own page, which says that codes were switched off.
    if (!refused || (opts.newDevice && hubErrorKind(error) === "joinCodesOff")) throw error;
    account.setRefusal(refused);
    if (loginToken) {
      try {
        await account.confirmRemoval(loginToken);
      } catch (e) {
        console.warn("cloud account: could not read the chain to check the removal:", e);
      }
      // Not a device of the chain, and the hub no longer has it, or signed it out before it was added (the account's
      // password changed, a full device turned it away): what the sign-in is for is a new one, which waits to be
      // added as any does. Not registered, the sign-in this open began ends with it: no session is kept for it.
      if (mayRegisterAfresh && (refused === "denied" || refused === "removed") && unjoined()) {
        const fresh = await registerAfresh(false).catch(async (error: unknown) => {
          await life.end().catch(() => undefined);
          throw error;
        });
        return fresh ?? account;
      }
    }
    return account;
  }
  // A lost device the account no longer lists (removed from another device) is no longer worth saying.
  if (account.lostDevice && account.chain && !account.chain.device(account.lostDevice)) {
    forgetIn(notes, lostDeviceKey(account.account));
    forgetIn(notes, lostWhyKey(account.account));
    account.lostDevice = null;
    account.lostWhy = null;
  }
  // "Sign in again" asked for a device the chain names by now (added
  // meanwhile, from the QR code it showed), or for another id: not wanted.
  const asked = readFrom(storage, afreshKey(account.account));
  if (asked !== null && (asked !== account.deviceId || !unjoined())) forgetIn(notes, afreshKey(account.account));
  // Asked for, or past its code window: a new device, whose window is open.
  // If the hub will not register one now, this one stays: its QR code still works.
  if (mayRegisterAfresh && loginToken && unjoined() && (asked === account.deviceId || (await sessionFlow.codeWindowLapsed()))) {
    const fresh = await registerAfresh(true);
    if (fresh) return fresh;
  }
  await account.keyring.load();
  if (account.standing === "active" && account.pinned) await account.settle();
  return account;
}
