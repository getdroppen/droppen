/*
 * Forgetting everything this browser keeps for an account (`CloudAccount.wipe`,
 * `CloudAccount.wipeLocal`): the key store in one transaction, then what the
 * account keeps elsewhere.
 */
import { DEVICE_KEYS_PREFIX, type KeyStore } from "@/lib/e2e";
import {
  type AccountStorage,
  ackKey,
  afreshKey,
  DEVICE_NOTE_PREFIX,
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
import { LOCAL_WRAP, LOCAL_WRAP_ID } from "../local-wrap";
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

/**
 * The kinds of record the key store keeps for one account, each named
 * `<kind><account>` or `<kind><account>/…`: its sealed keys with their lists,
 * the renewals under way, its keyring copy (`keyring.ts`).
 */
const ACCOUNT_KINDS = ["uk/", "uk-epochs/", "hk/", "hk-index/", "rn/", "keyring/"];

/** Whose record `name` is (`null`: no one account's, a name with no account in it too). */
function ownerOf(name: string): string | null {
  const kind = ACCOUNT_KINDS.find((k) => name.startsWith(k));
  return kind === undefined ? null : name.slice(kind.length).split("/", 1)[0] || null;
}

/** Whether `name` is a record of an account other than `account`. */
function isOthers(name: string, account: string): boolean {
  const owner = ownerOf(name);
  return owner !== null && owner !== account;
}

/** Whether `name` is what every account of the browser shares: the device keys with their seal keys, the local wrap key with its id. */
const isShared = (name: string) => name.startsWith(DEVICE_KEYS_PREFIX) || name === LOCAL_WRAP || name === LOCAL_WRAP_ID;

/**
 * Whether the browser keeps anything of an account other than `account`: a
 * record of its own in the key store (`names`, all there are), or the device
 * it is of that account (`storage`) — all there may be of a device still
 * waiting to be added. A storage that cannot be read says nothing; the key
 * store still does.
 */
function othersKept(names: readonly string[], storage: AccountStorage, account: string): boolean {
  const noted = keysIn(storage, DEVICE_NOTE_PREFIX).filter((key) => key !== DEVICE_NOTE_PREFIX);
  return names.some((name) => isOthers(name, account)) || noted.some((key) => key !== deviceKey(account));
}

/**
 * Everything a browser keeps for `account` (as device `deviceId`, when it
 * noted one), forgotten as far as the sign-in the browser is in lets it. The
 * key store goes in one transaction, which reads `life/v1` and every name
 * there is, and decides there:
 * - `ended` — the page's own sign-in (`life`'s id), or, for a page that could
 *   not open the account (`life` null: "sign out and remove this browser" on
 *   it), any sign-in of `account`, or none. With no other account in the
 *   browser ({@link othersKept}) the whole store is emptied, the device keys
 *   and the local wrap key with the rest. With one, those keys are what it
 *   opens with: they stay, and its own records do; everything else goes — the
 *   record, all that is `account`'s, the mirror key, any name this does not
 *   know. What is left is a browser signed out of the other account.
 * - `other` — another account's sign-in — or `none` — signed out since
 *   (or ended by a refusal): the device keys and the wrap key are the
 *   browser's, for that sign-in or the next, and stay; what is `account`'s
 *   alone goes, every record under its name, listed or not. No sign-in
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
    await store.update({ names: [LIFE], prefixes: [""] }, (view) => {
      const end = (read.end = decide(view.get(LIFE)));
      if (end === "again") return undefined;
      const names = view.list("");
      if (end !== "ended") return { delete: names.filter((name) => ownerOf(name) === account) };
      // The browser's notes are read here too, as late as they can be: a device another page notes before this is seen.
      if (!othersKept(names, storage, account)) return { clear: true };
      return { delete: names.filter((name) => !isShared(name) && !isOthers(name, account)) };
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
