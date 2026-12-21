/*
 * Where this browser keeps a machine's things: the `localStorage` and
 * `sessionStorage` keys of drafts, outboxes, dismissals and the like, and the
 * device copy's IndexedDB keys (`features/sessions/feed-persist.ts`).
 *
 * Before machines had keys every one of these named no machine — `rh.draft.
 * claude.<id>` — because the page had one. Now:
 *
 * - The local machine keeps exactly those keys. A local page is the same page
 *   it was, byte for byte in its storage, and an older build served by a
 *   rolled-back server still finds everything.
 * - Any other machine's are under `rh.m/<machine>/…` (`m/<machine>/…` in
 *   IndexedDB), so two machines' drafts for sessions that happen to share an
 *   id, or two machines' last folders, never meet.
 * - On droppen.app there is no local machine, and the keys from before were
 *   written for whichever machine was open at the time. Each is taken over by
 *   the first machine that asks for it ({@link claimMachineItem}): a session's
 *   draft by the machine of that session — the only one that ever asks for it
 *   — and a page-wide one (the last folder) by the machine open first after
 *   the upgrade. Taken over means moved: the old key is gone, so a draft
 *   cleared later cannot come back from it.
 * - A machine's key is only written after a claim of it, and a claim removes
 *   the old key, so finding both means a tab still on an older build — open
 *   across a deploy, or after a rollback — wrote the old key since. What it
 *   wrote is not dropped; a {@link ClaimResolver} says what the machine keeps.
 *   A page-wide value is written only through a claim, right before the
 *   write, so the old one is the newer and wins ({@link keepOld}). A draft or
 *   an outbox is claimed when its composer opens and then written straight to
 *   the machine's key, so either may be the newer: the newer draft revision
 *   wins (`newerSessionDraft`), and two outboxes are merged by message id
 *   (`mergeStoredOutboxes`).
 * - droppen.app is not rollback-safe for drafts and outboxes: an older build
 *   reads only the old keys, so what was moved to `rh.m/…` is out of its
 *   sight (until the newer build is back, and claims what the older one wrote
 *   meanwhile). The local page moves nothing, so a rollback there loses nothing.
 *
 * What belongs to this browser rather than a machine — the theme, the panel
 * widths, the hub account — keeps its key and does not come through here
 * (`DEVICE_KEYS` in `scripts/check-machine-keys.mjs`).
 */
import { LOCAL, type MachineKey } from "./key";

/** The slice of `Storage` used here. */
export interface KeyValueStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

/** The slice of `Storage` a walk over every key needs as well. */
export interface ListableStorage extends KeyValueStorage {
  readonly length: number;
  key(index: number): string | null;
}

/** The prefix of a machine's browser state. */
const LEGACY = "rh.";

/** The `localStorage`/`sessionStorage` key of `name` on `machine`: `rh.<name>` locally, `rh.m/<machine>/<name>` otherwise. */
export function machineStorageKey(machine: MachineKey, name: string): string {
  return machine === LOCAL ? `${LEGACY}${name}` : `${LEGACY}m/${encodeURIComponent(machine)}/${name}`;
}

/** The name in a key {@link machineStorageKey} built, or `null` for a key it never builds. */
function nameOf(key: string): string | null {
  const other = `${LEGACY}m/`;
  if (key.startsWith(other)) {
    // The machine is encoded, so the first `/` after it ends it.
    const end = key.indexOf("/", other.length);
    return end === -1 ? null : key.slice(end + 1);
  }
  return key.startsWith(LEGACY) ? key.slice(LEGACY.length) : null;
}

/**
 * Every key in `storage` whose name starts with `prefix`, on any machine:
 * `rh.<prefix>…` and `rh.m/<machine>/<prefix>…`.
 *
 * A list of them as they were, taken whole before the caller does anything
 * with one: removing what it was given, the caller walks a list that no
 * longer moves. Removed during a walk of `key(index)`, a key would shift the
 * ones after it down an index, and the walk would step over one.
 */
export function machineKeysNamed(storage: ListableStorage, prefix: string): string[] {
  const keys: string[] = [];
  for (let index = 0; index < storage.length; index++) {
    const key = storage.key(index);
    if (key !== null) keys.push(key);
  }
  return keys.filter((key) => nameOf(key)?.startsWith(prefix) === true);
}

/** Read `name` on `machine`. */
export function readMachineItem(storage: KeyValueStorage | null, machine: MachineKey, name: string): string | null {
  return storage ? storage.getItem(machineStorageKey(machine, name)) : null;
}

export function writeMachineItem(storage: KeyValueStorage | null, machine: MachineKey, name: string, value: string): void {
  storage?.setItem(machineStorageKey(machine, name), value);
}

export function removeMachineItem(storage: KeyValueStorage | null, machine: MachineKey, name: string): void {
  storage?.removeItem(machineStorageKey(machine, name));
}

/** The device copy's IndexedDB key of `name` on `machine`: `name` itself locally, `m/<machine>/<name>` otherwise. */
export function machineCacheKey(machine: MachineKey, name: string): string {
  return machine === LOCAL ? name : `m/${encodeURIComponent(machine)}/${name}`;
}
