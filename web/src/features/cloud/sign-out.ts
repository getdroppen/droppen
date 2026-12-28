import type { KeyStore } from "@/lib/e2e";
import { CloudAccount, endLife, LIFE, type LifeEnd, lifeEnd, type SelfRemoval, WipeError, wipeFailures } from "@/lib/hub/account";
import { clearSession, type HubApi, loadSession, type Proof } from "@/lib/hub/api";
import { deviceMirrorStore, forgetMirrorKey } from "@/lib/hub/mirror";
import { forgetPasskeySignIn } from "@/lib/hub/passkey-join";
import { cacheWipe } from "@/lib/local-cache";
import { disablePushOnSignOut } from "@/lib/push";
import { SIGN_IN_PATH } from "@/features/landing/route";
import { hubShell } from "@/features/machines/shells";
import { forgetRememberedHostNames } from "./device-names";
import { clearCachedEnrollCode } from "./enroll-code-cache";
import { endHubShell } from "./hub-shell";

/** Where a sign-out that could not clear everything leaves the list of what, for the sign-in screen. */
export const SIGN_OUT_FAILURES_KEY = "rh.cloud.signout-failures";

/** What failed, as one short line: `offline copies: …` or `offline copy key: …`. */
function failure(what: string, error: unknown): string {
  const detail = error instanceof Error ? error.message : String(error);
  return `${what}: ${detail}`.slice(0, 200);
}

/**
 * Clear what this device keeps of the account's machines: the offline copies
 * (the whole device cache — mirror copies and feed copies — emptied and
 * sealed, so a save still scheduled cannot put any of it back) and the mirror
 * key that sealed them, in `store` and in the default device store
 * (`deviceMirrorStore()`) if that is another. Every clear is waited for,
 * however long it takes. Returns what failed; empty when all of it went.
 */
export async function clearDeviceCopies(store?: KeyStore): Promise<string[]> {
  const stores = [...new Set([store, deviceMirrorStore()].filter((s): s is KeyStore => s !== undefined))];
  const results = await Promise.allSettled([cacheWipe(), ...stores.map((s) => forgetMirrorKey(s))]);
  const failures: string[] = [];
  results.forEach((result, i) => {
    if (result.status === "rejected") failures.push(failure(i === 0 ? "offline copies" : "offline copy key", result.reason));
  });
  return failures;
}

function rememberFailures(failures: string[], storage: Storage | undefined = globalThis.sessionStorage): void {
  try {
    storage?.setItem(SIGN_OUT_FAILURES_KEY, JSON.stringify(failures.slice(0, 8)));
  } catch (error) {
    console.warn("cloud: sign-out could not clear:", failures, error);
  }
}

/**
 * What the last sign-out in this tab could not clear (`null`: nothing failed,
 * or it was already taken). Read once: it is removed as it is read.
 */
export function takeSignOutFailures(storage: Storage | undefined = globalThis.sessionStorage): string[] | null {
  try {
    const raw = storage?.getItem(SIGN_OUT_FAILURES_KEY);
    if (raw === null || raw === undefined) return null;
    storage!.removeItem(SIGN_OUT_FAILURES_KEY);
    const list: unknown = JSON.parse(raw);
    const out = Array.isArray(list) ? list.filter((x): x is string => typeof x === "string").slice(0, 8) : [];
    return out.length ? out : null;
  } catch {
    return null;
  }
}

/**
 * Forget everything this browser holds for `account`: its keys
 * (`CloudAccount.wipe`: user keys, the cached keyring, the device keys unless
 * another account in this browser opens with them) and
 * then every offline copy with the key that sealed them
 * (`clearDeviceCopies`) — not when the wipe found the browser in a later
 * sign-in of the account, whose copies they are now. Found in another
 * account's sign-in, they go all the same: the copies are kept together, and
 * this account's must not outlive it (the other account's are fetched
 * again). Every clear is waited
 * for; what failed comes back, to be shown. What a removed device does, and
 * a device whose account was deleted.
 */
export async function wipeAccountHere(account: { wipe(): Promise<LifeEnd | void> }, store?: KeyStore): Promise<string[]> {
  clearCachedEnrollCode();
  const failures: string[] = [];
  let end: LifeEnd | void | undefined;
  try {
    end = await account.wipe();
  } catch (error) {
    failures.push(failure("keys", error));
    end = error instanceof WipeError ? error.end : undefined;
  }
  if (sharedToClear(end).copies) {
    const copies = await clearDeviceCopies(store).catch((error: unknown) => [failure("offline copies", error)]);
    failures.push(...copies);
  }
  return failures;
}

/**
 * A hub session a screen holds without an open account (one that could not be
 * opened): ended on sign-out too. `account` and `store`: whose keys "sign out
 * and remove this browser" forgets there (`CloudAccount.wipeLocal`).
 */
export interface HeldSession {
  api: Pick<HubApi, "logout">;
  token: string;
  account?: string;
  store?: KeyStore;
}

/** How long a sign-out waits on the hub for each call (the removal, the logout): it goes on without it after that. */
export const SIGN_OUT_HUB_MS = 10_000;
/** How long it waits for the push subscription to go (the device's row is itself capped shorter). */
const SIGN_OUT_PUSH_CAP_MS = 6_000;

/** `work`, or a rejection once `ms` have passed without it settling. */
function capped<T>(work: Promise<T>, ms: number, what: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${what} did not answer within ${Math.round(ms / 1000)} s`)), ms);
  });
  return Promise.race([work, late]).finally(() => clearTimeout(timer));
}

/**
 * After "sign out and remove this browser": the account's keys are gone from it, but the
 * account's devices still list it (it could not take itself off, or taking
 * itself off failed) — for the sign-in screen to say so, once.
 */
export const SIGN_OUT_STILL_LISTED_KEY = "rh.cloud.signout-still-listed";

/** Why a removed browser is still listed: what it could not do ({@link SelfRemoval}), or `failed: <why>`. */
export type StillListed = Exclude<SelfRemoval, "removable"> | "unopened" | `failed: ${string}`;

/** Whether the account's devices name this one: active, or waiting to be after it joined with recovery words or a passkey. One only signed in is not among them. */
export const isListed = (account: Pick<CloudAccount, "standing">): boolean => account.standing === "active" || account.standing === "pending";

/** Why the account still lists the browser that was just signed out and wiped (`null`: it does not, or it was taken). Read once. */
export function takeStillListed(storage: Storage | undefined = globalThis.sessionStorage): StillListed | null {
  try {
    const raw = storage?.getItem(SIGN_OUT_STILL_LISTED_KEY);
    if (raw === null || raw === undefined) return null;
    storage!.removeItem(SIGN_OUT_STILL_LISTED_KEY);
    return /^(notActive|notAdmin|lastAdmin|keepsSignIn|heldBack|unopened)$/.test(raw) || raw.startsWith("failed: ") ? (raw.slice(0, 240) as StillListed) : null;
  } catch {
    return null;
  }
}

export interface SignOutOptions {
  /**
   * "Sign out and remove this browser" (a shared or borrowed computer): it
   * takes itself out of the account's devices where it may
   * (`CloudAccount.selfRemoval`), then forgets its user keys and
   * everything else it kept for the account (`CloudAccount.wipe`), whether it
   * could take itself out or not — its device keys too, unless another
   * account in this browser opens with them. Without it (the default: a computer of
   * one's own) the device keys stay, and signing in again opens it as before.
   */
  removeBrowser?: boolean;
  /** Stops this browser's notifications ({@link disablePushOnSignOut}): stands in for the page's in tests. */
  dropPush?: () => Promise<void>;
  /** How long each hub call may take ({@link SIGN_OUT_HUB_MS}; tests make it short). */
  hubWithinMs?: number;
  /**
   * Where the page goes once it is all done, told what could not be cleared
   * and why the account still lists this browser, if it does. Without it
   * (the app's sign-out) both are kept for the sign-in screen and the page
   * goes there. The move notice on the hub's origin
   * (`features/hosts/legacy.tsx`) says them itself: the app host's sign-in
   * screen could not read this origin's storage.
   */
  finish?: (result: SignOutResult) => void;
}

/** What a sign-out could not clear, and why the account still lists the browser it removed ({@link SignOutOptions.finish}). */
export interface SignOutResult {
  failures: string[];
  stillListed: StillListed | null;
}

/** End the sign-in `account` opened into or, a screen that opened none, whichever of `held`'s account the browser is in: what it found (nothing known without either). */
function endSignIn(account: CloudAccount | undefined, held: HeldSession | undefined): Promise<LifeEnd | undefined> {
  if (account?.life) return account.life.end();
  if (held?.store && held.account) return endLife(held.store, { account: held.account });
  return Promise.resolve(undefined);
}

/** Which sign-in the browser is in, as ending the page's would find it ({@link endSignIn}; `ended`: still that one), read without ending it (`undefined`: not known). */
async function signInNow(account: CloudAccount | undefined, held: HeldSession | undefined): Promise<LifeEnd | undefined> {
  const store = account?.life ? account.store : held?.store;
  const of = account?.life ? { id: account.life.id, account: account.account } : held?.account ? { account: held.account } : null;
  if (!store || !of) return undefined;
  return store.get(LIFE).then(
    (value) => lifeEnd(value, of),
    () => undefined,
  );
}

/**
 * What a page that lets go of its sign-in clears of what the browser's tabs
 * share, by what ending or wiping it found (`found`; `undefined`: not known,
 * and all of it goes, as it always did). The browser in a later sign-in of
 * the account (`again`) keeps all of it: the notifications, the account's
 * host names (whose seal reaches every tab) and the offline copies with
 * their key are that sign-in's. In another account's (`other`) the
 * notifications are that one's; the host names are this account's, and go;
 * the copies go too, as they always did (they are kept together, and this
 * account's must not outlive it). The kept session is read again just before
 * it goes ({@link ownsKeptSession}); the account's notes go with its keys
 * (`forgetBrowser`).
 */
export function sharedToClear(found: LifeEnd | null | undefined | void): { push: boolean; hostNames: boolean; copies: boolean } {
  return { push: found !== "again" && found !== "other", hostNames: found !== "again", copies: found !== "again" };
}

/**
 * Whether the browser's kept session (`rh.hub.session`, which every tab of
 * it shares) is this page's to clear as it lets go of a sign-in, read just
 * before it is cleared: yes when it is the one the page held (`token`; an
 * empty one is none), or belongs to no sign-in — the browser is in none
 * (`life/v1` in `store`, which a sign-in writes before it keeps a session);
 * no while the browser is in a sign-in whose session it may be. A store that
 * does not answer leaves it to what the page found (`end`): its own sign-in
 * ended, or the page holds nothing to tell by.
 */
export async function ownsKeptSession(store: KeyStore | undefined, end: LifeEnd | null | undefined, token: string | null | undefined): Promise<boolean> {
  const kept = loadSession();
  if (!kept || (token && kept.token === token)) return true;
  // Whether the browser is in none (`undefined`: the store did not answer, or the page has none to ask).
  const inNone = await store?.get(LIFE).then(
    (value) => value === undefined,
    () => undefined,
  );
  return inNone ?? (end === "ended" || (end === undefined && token === undefined));
}

/**
 * End the hub session. Either way this browser's notifications stop and the
 * offline copies on it go — cleared and sealed, so a save still scheduled
 * cannot put any of it back, and their key forgotten — unless the browser is
 * in another sign-in by now, whose they are ({@link sharedToClear}). The kept
 * session goes before the hub is waited on, and only if no sign-in is there
 * by then ({@link ownsKeptSession}). The device keys stay
 * (they are this browser's: signing in again opens it as before), unless
 * `removeBrowser` ({@link SignOutOptions}). The page is replaced only once all
 * of that has landed; whatever could not be cleared is kept for the sign-in
 * screen ({@link takeSignOutFailures}), and so is a removed browser the
 * account still lists ({@link takeStillListed}). The hub gets
 * {@link SIGN_OUT_HUB_MS} for each call; removing the browser wipes it in a
 * `finally` right after its removal is tried, before the logout, so a hub
 * that does not answer cannot keep the keys here.
 */
export async function signOut(from?: CloudAccount, held?: HeldSession, opts: SignOutOptions = {}): Promise<void> {
  clearCachedEnrollCode();
  const shell = hubShell();
  const account = shell?.account ?? from;
  const remove = opts.removeBrowser === true;
  const hubMs = opts.hubWithinMs ?? SIGN_OUT_HUB_MS;
  const failures: string[] = [];
  // Before all else, nothing more is taken from the account's mailbox (its follower, a read, an acknowledgement).
  account?.life?.mail.stop();
  // What the browser shares is left to the sign-in it is in, if that is not this page's any more (`sharedToClear`).
  const now = sharedToClear(await signInNow(account, held));
  // Then, while the devices are still reached: the subscription goes (its device's row, then the browser's own).
  if (now.push) await capped((opts.dropPush ?? (() => disablePushOnSignOut()))(), SIGN_OUT_PUSH_CAP_MS, "the push subscription").catch(() => undefined);
  // Every machine's copy stops following (nothing is saved after this), its channel goes, and renewals stop.
  endHubShell();
  // Seal and drop remembered host names at once so mounted screens (e.g. DevicesPanel) cannot write them back before navigation.
  const accountId = account?.account ?? held?.account;
  if (accountId && now.hostNames) forgetRememberedHostNames(accountId);
  let stillListed: StillListed | null = null;
  // What a wipe found, if it wiped (a failed one says, as it can).
  let wiped: LifeEnd | undefined;
  const wipeFailed = (error: unknown) => {
    failures.push(...wipeFailures(error).map((f) => `device keys: ${f}`));
    return error instanceof WipeError ? error.end : undefined;
  };
  if (remove && account) {
    // Off the account's devices, while its session is still renewed: signed by itself, its last entry. The
    // link goes first, so the hub closing it for the removal is not taken for a removal by another device.
    shell?.link.stop();
    // Read again just before the removal: in a later sign-in of the account, the device is that sign-in's, and
    // stays on the account with its keys. This page stops and goes to the sign-in page, as when another page
    // ends its sign-in.
    if ((await signInNow(account, held)) === "again") {
      account.stopSession?.();
      return opts.finish ? opts.finish({ failures, stillListed: null }) : location.replace(SIGN_IN_PATH);
    }
    try {
      const why = account.selfRemoval();
      if (why === "removable") {
        try {
          await capped(account.removeSelf(), hubMs, "the hub");
        } catch (error) {
          stillListed = `failed: ${error instanceof Error ? error.message : String(error)}`;
        }
      } else if (isListed(account)) stillListed = why;
    } finally {
      // Right after the attempt, whatever came of it, and before anything else waits on the hub: a page
      // closed from here on leaves no key behind.
      wiped = await account.wipe().catch(wipeFailed);
    }
  } else if (remove && held?.account && held.store) {
    // A screen that could not open the account: its keys, as this browser noted them, go all the same.
    wiped = await CloudAccount.wipeLocal(held.store, held.account).catch(wipeFailed);
    stillListed = "unopened";
  }
  account?.stopSession?.();
  // The browser's sign-in ends (`life/v1`): no page that opened under it writes for it any more, and a
  // session one of them keeps cannot sign the browser in again.
  const ended = await endSignIn(account, held).catch((error: unknown) => {
    failures.push(failure("sign-in", error));
    return undefined;
  });
  // What it found, as one: what its own wipe found (which ended the sign-in, if it was there), unless a sign-in is there by now.
  const found = ended && ended !== "none" ? ended : (wiped ?? ended);
  // Which passkey this tab signed in with is the signed-in person's: not kept past them.
  forgetPasskeySignIn();
  // Sealed at once: nothing scheduled can write a copy back from here on.
  const clearing = sharedToClear(found).copies ? clearDeviceCopies(account?.store ?? (remove ? held?.store : undefined)) : Promise.resolve([]);
  // A screen with no account open (it could not open one) still holds the session it was opening with.
  const token = account ? account.session.token : held?.token;
  // The kept session, before anything waits on the hub: a sign-in made meanwhile keeps its own (`ownsKeptSession`).
  if (await ownsKeptSession(account?.store ?? held?.store, found, token)) clearSession();
  try {
    const api = shell?.api ?? account?.api ?? held?.api;
    if (api && token) await capped(api.logout(token), hubMs, "the hub");
  } catch {
    // signed out locally either way (a browser that removed itself has no session left to end)
  }
  shell?.link.stop();
  failures.unshift(...(await clearing));
  if (opts.finish) {
    if (failures.length) console.warn("cloud: sign-out could not clear:", failures);
    return opts.finish({ failures, stillListed });
  }
  if (failures.length) {
    console.warn("cloud: sign-out could not clear:", failures);
    rememberFailures(failures);
  }
  if (stillListed) {
    try {
      globalThis.sessionStorage?.setItem(SIGN_OUT_STILL_LISTED_KEY, stillListed);
    } catch {
      // the sign-in screen does not say it
    }
  }
  // The sign-in page, which also shows what could not be cleared.
  location.replace(SIGN_IN_PATH);
}

// ------------------------------------------------------------ deleting the account

/** Where this tab says the account it was in has just been deleted, for the sign-in screen (once). */
export const ACCOUNT_DELETED_KEY = "rh.cloud.account-deleted";

let deleting = false;

/**
 * Whether this page is deleting its account right now: the hub ending the
 * account's sessions and sockets meanwhile is that deletion, not a refusal
 * of this device to show (`cloud-app.tsx`).
 */
export function deletingAccount(): boolean {
  return deleting;
}

/**
 * Delete the account at the hub (`DELETE /v1/account`: `confirm`, the
 * account's e-mail address as typed, and proof it is still the person), then
 * leave it here ({@link leaveDeletedAccount}). A refusal changes nothing
 * here, and is thrown — unless the hub said meanwhile that the account is
 * gone (its socket's `error account_deleted`, a renewal's `410`: refusal
 * `deleted`), when the deletion was taken whatever became of its answer (a
 * connection lost on the way back): this browser leaves all the same.
 * `leave` stands in for the page's leaving (tests).
 */
export async function deleteAccount(
  account: Pick<CloudAccount, "api" | "session" | "refusal">,
  input: { confirm: string; proof: Proof; email: string | null },
  leave: (account: CloudAccount, email: string | null) => Promise<void> = leaveDeletedAccount,
): Promise<void> {
  deleting = true;
  try {
    await account.api.deleteAccount(account.session.token, input.confirm.trim(), input.proof);
  } catch (error) {
    if (account.refusal !== "deleted") {
      deleting = false;
      throw error;
    }
  }
  await leave(account as CloudAccount, input.email);
}

/**
 * The account was deleted at the hub: forget it in this browser — its keys
 * and every offline copy, as a removed device does ({@link wipeAccountHere}),
 * the session, the passkey this tab signed in with and the known-client
 * token kept for its address — and leave as a sign-out does, for the sign-in
 * screen, which says the account was deleted (and what could not be
 * cleared). Nothing is asked of the hub: it ended every session already.
 */
export async function leaveDeletedAccount(account: CloudAccount, email: string | null): Promise<void> {
  const shell = hubShell();
  endHubShell();
  account.stopSession();
  shell?.link.stop();
  forgetPasskeySignIn();
  if (email) await account.api.forgetKnownClient(email);
  // Its keys, notes and host names, and the offline copies: not a later sign-in's of the account (`forgetBrowser`, `sharedToClear`).
  const failures = await wipeAccountHere(account, account.store);
  // Its session, ended at the hub, unless a sign-in is there by now (`ownsKeptSession`).
  if (await ownsKeptSession(account.store, account.wipedIn, account.session.token)) clearSession();
  if (failures.length) {
    console.warn("cloud: the deleted account could not be cleared from this browser:", failures);
    rememberFailures(failures);
  }
  markAccountDeleted();
  location.replace(SIGN_IN_PATH);
}

/** Say on this tab's next sign-in screen that its account was deleted. */
export function markAccountDeleted(storage: Storage | undefined = globalThis.sessionStorage): void {
  try {
    storage?.setItem(ACCOUNT_DELETED_KEY, "1");
  } catch {
    // the sign-in screen just says nothing of it
  }
}

/** Whether this tab's account was just deleted (read once: it is removed as it is read). */
export function takeAccountDeleted(storage: Storage | undefined = globalThis.sessionStorage): boolean {
  try {
    if (!storage || storage.getItem(ACCOUNT_DELETED_KEY) === null) return false;
    storage.removeItem(ACCOUNT_DELETED_KEY);
    return true;
  } catch {
    return false;
  }
}

/**
 * Where the pairing screen was when it asked to sign in again (the tab:
 * `qr` or `code`), for the sign-in screen to say why and the pairing screen
 * to open on once this browser is back (`sessionStorage`: this tab only).
 */
export const PAIRING_RESUME_KEY = "rh.cloud.pairing-resume";

export type PairingResume = "qr" | "code";

/** The pairing screen's tab to come back to after a sign-in, if it asked for one (not taken: see {@link clearPairingResume}). */
export function pairingResume(storage: Storage | undefined = globalThis.sessionStorage): PairingResume | null {
  try {
    const v = storage?.getItem(PAIRING_RESUME_KEY);
    return v === "qr" || v === "code" ? v : null;
  } catch {
    return null;
  }
}

export function clearPairingResume(storage: Storage | undefined = globalThis.sessionStorage): void {
  try {
    storage?.removeItem(PAIRING_RESUME_KEY);
  } catch {
    // nothing kept
  }
}

/**
 * "Sign in again" from the pairing screen: this browser's device never
 * joined the chain and may no longer open a numeric code (it signed in too
 * long ago), so the next sign-in registers it afresh — a new device, a new
 * window — and the pairing screen opens on `mode` again. Then an ordinary
 * sign-out (`signOut`). A device the chain names by then keeps its id
 * (`CloudAccount.registerAfreshOnSignIn`).
 */
export async function signInAgainToPair(
  account: CloudAccount,
  mode: PairingResume,
  opts: { storage?: Storage; signOut?: (account: CloudAccount) => Promise<void> } = {},
): Promise<void> {
  account.registerAfreshOnSignIn();
  try {
    (opts.storage ?? globalThis.sessionStorage)?.setItem(PAIRING_RESUME_KEY, mode);
  } catch {
    // the sign-in screen says nothing, and the pairing screen opens on its QR code
  }
  await (opts.signOut ?? signOut)(account);
}
