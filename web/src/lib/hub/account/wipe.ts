/*
 * Forgetting everything this browser keeps for an account (`CloudAccount.wipe`,
 * `CloudAccount.wipeLocal`): the key store in one transaction, then what the
 * account keeps elsewhere.
 */
import type { KeyStore } from "@/lib/e2e";
import {
  type AccountStorage,
  ackKey,
  afreshKey,
  deviceKey,
  deviceSignKey,
  forgetIn,
  HINTS,
  hintKey,
  hostKeyRequestKey,
  hostKeysSentPrefix,
  joinedKey,
  keptDisputesKey,
  keyRequestKey,
  keysIn,
  LIFE_IN_IDB,
  localAssuredKey,
  lostDeviceKey,
  lostWhyKey,
  mainMachineKey,
  readFrom,
  reEnrollConnectedKey,
  reEnrollDismissedKey,
  registeredDismissedKey,
  selectedMachineKey,
  signInChangesKey,
  writeTo,
} from "../account-storage";
import { forgetPendingReencrypts } from "../deliver";
import { forgetRememberedHostNames } from "../host-names";
import { parseStored, type SeenStore, seenKey } from "../seen-store";
import { type AccountLife, LIFE, type LifeEnd, lifeEnd, tellOtherPages } from "./life";

/** What a wipe could not forget, each step on its own (`CloudAccount.wipe`, `CloudAccount.wipeLocal`); `end`, what it found of the sign-in, when it knows. */
export class WipeError extends Error {
  constructor(
    readonly failures: string[],
    readonly end?: LifeEnd,
  ) {
    super(failures.join("; "));
    this.name = "WipeError";
  }
}

/** The failures a wipe's error names: each of a {@link WipeError}'s, or the error itself. */
export function wipeFailures(error: unknown): string[] {
  if (error instanceof WipeError) return error.failures;
  return [error instanceof Error ? error.message : String(error)];
}

/** What is `account`'s alone in the key store: its sealed keys (each listed under its prefix) with their lists, and its keyring copy. */
const ownPrefixes = (account: string) => [`uk/${account}/`, `hk/${account}/`, `rn/${account}/`];
const ownNames = (account: string) => [`uk-epochs/${account}`, `hk-index/${account}`, `keyring/${account}`];

/**
 * Everything a browser keeps for `account` (as device `deviceId`, when it
 * noted one), forgotten as far as the sign-in the browser is in lets it. The
 * key store goes in one transaction, which reads `life/v1` and decides there:
 * - `ended` — the page's own sign-in (`life`'s id), or, for a page that could
 *   not open the account (`life` null: "sign out and remove this browser" on
 *   it), any sign-in of `account`, or none: the whole store is emptied — the
 *   record, the device keys, the local wrap key and its id, the mirror key,
 *   every account's sealed keys with their lists, the keyring copies. The
 *   wrap key is the browser's, so nothing sealed under it outlives it.
 * - `other` — another account's sign-in — or `none` — signed out since
 *   (or ended by a refusal): the device keys and the wrap key are the
 *   browser's, for that sign-in or the next, and stay; what is `account`'s
 *   alone goes, every record under its prefixes, listed or not. No sign-in
 *   uses them: a later one of `account` finds `again`.
 * - `again` — a later sign-in of `account`: nothing, here or anywhere else.
 *   What is kept is that sign-in's.
 * Then, unless `again`, the account's notes, its pending re-encryptions, its
 * host names and seen record. A step that fails does not
 * stop the next: what failed is thrown at the end ({@link WipeError}), with
 * what was found. A key store that would not answer at all is read again on
 * its own for that.
 */
export async function forgetBrowser(input: {
  store: KeyStore;
  storage: AccountStorage;
  account: string;
  deviceId: string | null;
  life: AccountLife | null;
  forgetSeen: () => Promise<void>;
}): Promise<LifeEnd> {
  const { store, storage, account, deviceId, life } = input;
  const failures: string[] = [];
  const step = async (what: string, work: () => Promise<void> | void): Promise<void> => {
    try {
      await work();
    } catch (error) {
      failures.push(`${what}: ${error instanceof Error ? error.message : String(error)}`.slice(0, 200));
    }
  };
  life?.stop();
  // Before the record goes (as `endLife` notes it): no kept session makes it again.
  writeTo(storage, LIFE_IN_IDB, "1");
  const of = life ? { id: life.id, account } : { account };
  const decide = (value: unknown): LifeEnd => {
    const end = lifeEnd(value, of);
    return !life && end === "none" ? "ended" : end;
  };
  const read: { end: LifeEnd | null } = { end: null };
  await step("device keys", async () => {
    await store.update({ names: [LIFE], prefixes: ownPrefixes(account) }, (view) => {
      const end = (read.end = decide(view.get(LIFE)));
      if (end === "ended") return { clear: true };
      if (end === "other" || end === "none") return { delete: [...ownPrefixes(account).flatMap((prefix) => view.list(prefix)), ...ownNames(account)] };
      return undefined;
    });
    if (read.end === "ended") tellOtherPages();
  });
  // A transaction that did not commit: what it would have found, read on its own. A store that answers nothing
  // leaves the rest to go as it always did.
  const found: LifeEnd = failures.length ? await store.get(LIFE).then(decide, () => "ended" as const) : (read.end ?? "none");
  if (found === "again") {
    console.info("cloud account: this browser is in a later sign-in to the account since this page opened: its wipe leaves what is kept as it is");
    if (failures.length) throw new WipeError(failures, found);
    return found;
  }
  await step("pending re-encryptions", () => forgetPendingReencrypts(account));
  // The browser's notes (forgetting one never throws).
  const notes = [deviceKey(account), deviceSignKey(account), lostDeviceKey(account), lostWhyKey(account), afreshKey(account)];
  if (deviceId) notes.push(hostKeyRequestKey(account, deviceId), keyRequestKey(account, deviceId), joinedKey(account, deviceId), ackKey(account, deviceId));
  // What it sealed each device lately, one note per device (`hostKeysSentKey`): as this device, or one it was before.
  notes.push(...keysIn(storage, hostKeysSentPrefix(account)));
  notes.push(reEnrollDismissedKey(account), reEnrollConnectedKey(account), keptDisputesKey(account), localAssuredKey(account));
  // What its pages remember of it: the device in view and the main device, the account view's notes, the hints put away.
  notes.push(selectedMachineKey(account), mainMachineKey(account), signInChangesKey(account), registeredDismissedKey(account), ...HINTS.map((hint) => hintKey(hint, account)));
  for (const key of notes) forgetIn(storage, key);
  forgetRememberedHostNames(account, storage);
  await step("seen record", () => input.forgetSeen());
  // Where older pages read it (`localStorage`), as the notes above: what forgets it here is not the account's own write.
  forgetIn(storage, seenKey(account));
  if (failures.length) throw new WipeError(failures, found);
  return found;
}

/** {@link forgetBrowser} for a page that could not open `account` (the user's "sign out and remove this browser" on it), as the browser noted the account. */
export function forgetUnopened(store: KeyStore, account: string, storage: AccountStorage, seen: SeenStore): Promise<LifeEnd> {
  return forgetBrowser({
    store,
    storage,
    account,
    deviceId: readFrom(storage, deviceKey(account)),
    life: null,
    forgetSeen: async () => {
      await seen.update(account, (raw) => {
        const stored = parseStored(raw);
        return stored.seen === null ? undefined : { ...stored, seen: null };
      });
    },
  });
}
