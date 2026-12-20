/*
 * Forgetting everything this browser keeps for an account, every step tried
 * whatever the others did (`CloudAccount.wipe`, `CloudAccount.wipeLocal`).
 */
import { forgetDeviceKeys, type KeyStore } from "@/lib/e2e";
import {
  type AccountStorage,
  ackKey,
  afreshKey,
  deviceKey,
  deviceSignKey,
  forgetIn,
  hostKeyRequestKey,
  joinedKey,
  keptDisputesKey,
  keyRequestKey,
  localAssuredKey,
  lostDeviceKey,
  lostWhyKey,
  readFrom,
  reEnrollConnectedKey,
  reEnrollDismissedKey,
} from "../account-storage";
import { forgetPendingReencrypts } from "../deliver";
import { forgetRememberedHostNames } from "../host-names";
import { HostKeyVault, Keyring, RenewalStash, UserKeyVault } from "../keyring";
import { forgetLocalWrapKey } from "../local-wrap";
import { parseStored, type SeenStore, seenKey } from "../seen-store";
import { type AccountLife, endLife } from "./life";

/** What a wipe could not forget, each step on its own (`CloudAccount.wipe`, `CloudAccount.wipeLocal`). */
export class WipeError extends Error {
  constructor(readonly failures: string[]) {
    super(failures.join("; "));
    this.name = "WipeError";
  }
}

/** The failures a wipe's error names: each of a {@link WipeError}'s, or the error itself. */
export function wipeFailures(error: unknown): string[] {
  if (error instanceof WipeError) return error.failures;
  return [error instanceof Error ? error.message : String(error)];
}

/**
 * Everything a browser keeps for `account` (as device `deviceId`, when it
 * noted one), forgotten one step at a time: every step is tried whatever an
 * earlier one did, and what failed is thrown at the end ({@link WipeError}).
 * First the sign-in ends: `life`'s, the one the page opened into, if the
 * browser is still in it; with none (a page that could not open the
 * account), whichever the browser is in. A page whose sign-in a later one
 * replaced forgets nothing more when that is the same account's: the keys,
 * records and notes are the new sign-in's now. When it is another account's,
 * the browser's device keys and wrap key are that sign-in's, and stay; what
 * is `account`'s alone (its sealed keys, keyring copy, notes, seen record)
 * goes all the same.
 */
export async function forgetBrowser(input: {
  store: KeyStore;
  storage: AccountStorage;
  account: string;
  deviceId: string | null;
  life: AccountLife | null;
  vaults: [UserKeyVault, HostKeyVault, RenewalStash, { wipe(): Promise<void> }];
  forgetSeen: () => Promise<void>;
}): Promise<void> {
  const { store, storage, account, deviceId } = input;
  const [vault, hostKeys, renewalStash, keyring] = input.vaults;
  const failures: string[] = [];
  const step = async <T>(what: string, work: () => Promise<T> | T): Promise<T | undefined> => {
    try {
      return await work();
    } catch (error) {
      failures.push(`${what}: ${error instanceof Error ? error.message : String(error)}`.slice(0, 200));
      return undefined;
    }
  };
  const ended = await step("sign-in", () => (input.life ? input.life.end() : endLife(store, "any", storage)));
  if (ended === "again") {
    console.info(`cloud account: ${account} was signed in again in this browser since this page opened: its wipe leaves that sign-in's keys as they are`);
    return;
  }
  // The keys that sign as this device and open what it was sealed, first: the browser's, so not when another
  // account's sign-in holds them now. What is this account's alone goes all the same.
  if (ended !== "other") {
    await step("device keys", () => forgetDeviceKeys(store));
    await step("local wrap key", () => forgetLocalWrapKey(store));
  }
  await step("user keys", () => vault.wipe());
  await step("host keys", () => hostKeys.wipe());
  await step("renewals", () => renewalStash.wipe());
  await step("keyring copy", () => keyring.wipe());
  await step("pending re-encryptions", () => forgetPendingReencrypts(account));
  // The browser's notes (forgetting one never throws).
  const notes = [deviceKey(account), deviceSignKey(account), lostDeviceKey(account), lostWhyKey(account), afreshKey(account)];
  if (deviceId) notes.push(hostKeyRequestKey(account, deviceId), keyRequestKey(account, deviceId), joinedKey(account, deviceId), ackKey(account, deviceId));
  notes.push(reEnrollDismissedKey(account), reEnrollConnectedKey(account), keptDisputesKey(account), localAssuredKey(account));
  for (const key of notes) forgetIn(storage, key);
  forgetRememberedHostNames(account, storage);
  await step("seen record", () => input.forgetSeen());
  // Where older pages read it (`localStorage`), as the notes above: what forgets it here is not the account's own write.
  forgetIn(storage, seenKey(account));
  if (failures.length) throw new WipeError(failures);
}

/**
 * The vaults a wipe forgets `account`'s keys through, made over `store`
 * itself: not an open account's, which write nothing once it stopped
 * (`gate.ts`) — and a wipe stops it first.
 */
export function vaultsOver(store: KeyStore, account: string, deviceId: string): [UserKeyVault, HostKeyVault, RenewalStash, Keyring] {
  const keyring = new Keyring({ list: async () => [], put: async () => undefined }, store, account, deviceId);
  return [new UserKeyVault(store, account), new HostKeyVault(store, account), new RenewalStash(store, account), keyring];
}

/** {@link forgetBrowser} for a page that could not open `account`: its vaults made over `store`, as the browser noted them. */
export function forgetUnopened(store: KeyStore, account: string, storage: AccountStorage, seen: SeenStore): Promise<void> {
  const deviceId = readFrom(storage, deviceKey(account));
  return forgetBrowser({
    store,
    storage,
    account,
    deviceId,
    life: null,
    vaults: vaultsOver(store, account, deviceId ?? ""),
    forgetSeen: async () => {
      await seen.update(account, (raw) => {
        const stored = parseStored(raw);
        return stored.seen === null ? undefined : { ...stored, seen: null };
      });
    },
  });
}
