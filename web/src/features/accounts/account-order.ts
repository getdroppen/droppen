/*
 * Browser-local display order for managed accounts.
 *
 * Stored per machine under `machineStorageKey(machine, "settings.accounts-order")`
 * (`rh.settings.accounts-order` locally, `rh.m/<machine>/settings.accounts-order`
 * remotely). Only affects UI display order in Settings › Agents & accounts and
 * `AccountPicker` / `AccountRows` in this browser; never mutates server state
 * or auto-rotation rules.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import {
  machineStorageKey,
  readMachineItem,
  writeMachineItem,
  type KeyValueStorage,
} from "@/lib/machines/storage";
import type { Account } from "./use-accounts";

/** Per-machine storage suffix (expanded via `machineStorageKey`). */
export const ACCOUNT_ORDER_NAME = "settings.accounts-order";

const listenersByMachine = new Map<MachineKey, Set<() => void>>();

function notifyMachine(machine: MachineKey): void {
  const set = listenersByMachine.get(machine);
  if (!set) return;
  for (const fn of set) fn();
}

function defaultStorage(): KeyValueStorage | null {
  if (typeof window === "undefined") return null;
  try {
    return window.localStorage ?? null;
  } catch {
    return null;
  }
}

/** Parse a stored JSON array of account ids, falling back to `[]` if corrupted. */
export function parseAccountOrder(raw: string | null): string[] {
  if (!raw) return [];
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const seen = new Set<string>();
    const out: string[] = [];
    for (const item of parsed) {
      if (typeof item !== "string" || item.length === 0 || seen.has(item)) continue;
      seen.add(item);
      out.push(item);
    }
    return out;
  } catch {
    return [];
  }
}

/**
 * Reconcile a saved order against the current account list:
 * - Drops deleted ids and duplicates;
 * - Preserves relative order of remaining saved ids;
 * - Appends newly added accounts at the end in server order.
 */
export function reconcileAccountOrder(accounts: readonly { id: string }[], storedIds: readonly string[]): string[] {
  const present = new Set(accounts.map((a) => a.id));
  const seen = new Set<string>();
  const out: string[] = [];
  for (const id of storedIds) {
    if (!present.has(id) || seen.has(id)) continue;
    seen.add(id);
    out.push(id);
  }
  for (const account of accounts) {
    if (seen.has(account.id)) continue;
    seen.add(account.id);
    out.push(account.id);
  }
  return out;
}

/** Return `accounts` ordered according to `storedIds` (new accounts appended, deleted ignored). */
export function sortAccountsByOrder<T extends { id: string }>(
  accounts: readonly T[],
  storedIds: readonly string[],
): T[] {
  if (accounts.length <= 1 || storedIds.length === 0) return [...accounts];
  const byId = new Map(accounts.map((a) => [a.id, a]));
  const orderedIds = reconcileAccountOrder(accounts, storedIds);
  const out: T[] = [];
  for (const id of orderedIds) {
    const item = byId.get(id);
    if (item) out.push(item);
  }
  return out;
}

/**
 * Merge a tab's reordered `visibleNext` ids back into the latest `localStorage`
 * list (`latestStored`) so unknown ids added and ordered in another tab stay
 * in their chosen slots instead of being overwritten or pushed to the end.
 */
export function mergeReorderedIds(latestStored: readonly string[], visibleNext: readonly string[]): string[] {
  const visibleSet = new Set(visibleNext);
  const dedupedLatest: string[] = [];
  const seenLatest = new Set<string>();
  for (const id of latestStored) {
    if (typeof id !== "string" || id.length === 0 || seenLatest.has(id)) continue;
    seenLatest.add(id);
    dedupedLatest.push(id);
  }
  const merged: string[] = [];
  const seen = new Set<string>();
  let cursor = 0;
  for (const id of dedupedLatest) {
    if (visibleSet.has(id)) {
      while (cursor < visibleNext.length && seen.has(visibleNext[cursor]!)) cursor++;
      const nextId = visibleNext[cursor++];
      if (nextId !== undefined) {
        seen.add(nextId);
        merged.push(nextId);
      }
    } else if (!seen.has(id)) {
      seen.add(id);
      merged.push(id);
    }
  }
  for (const id of visibleNext) {
    if (!seen.has(id)) {
      seen.add(id);
      merged.push(id);
    }
  }
  return merged;
}

/** Pure immutable move of an id from `fromIndex` to `toIndex` (clamped). */
export function moveAccountId(ids: readonly string[], fromIndex: number, toIndex: number): string[] {
  if (ids.length <= 1) return [...ids];
  if (fromIndex < 0 || fromIndex >= ids.length) return [...ids];
  const clampedTo = Math.max(0, Math.min(ids.length - 1, toIndex));
  if (fromIndex === clampedTo) return [...ids];
  const next = [...ids];
  const [moved] = next.splice(fromIndex, 1);
  if (moved !== undefined) next.splice(clampedTo, 0, moved);
  return next;
}

export function readAccountOrder(machine: MachineKey, storage: KeyValueStorage | null = defaultStorage()): string[] {
  if (!storage) return [];
  try {
    return parseAccountOrder(readMachineItem(storage, machine, ACCOUNT_ORDER_NAME));
  } catch {
    return [];
  }
}

export function writeAccountOrder(
  machine: MachineKey,
  ids: readonly string[],
  storage: KeyValueStorage | null = defaultStorage(),
): void {
  const seen = new Set<string>();
  const clean: string[] = [];
  for (const id of ids) {
    if (typeof id !== "string" || id.length === 0 || seen.has(id)) continue;
    seen.add(id);
    clean.push(id);
  }
  if (storage) {
    try {
      writeMachineItem(storage, machine, ACCOUNT_ORDER_NAME, JSON.stringify(clean));
    } catch {
      // Blocked or full storage: keep in-memory state responsive without crashing.
    }
  }
  notifyMachine(machine);
}

function subscribeAccountOrder(machine: MachineKey, listener: () => void): () => void {
  let set = listenersByMachine.get(machine);
  if (!set) {
    set = new Set();
    listenersByMachine.set(machine, set);
  }
  set.add(listener);

  const key = machineStorageKey(machine, ACCOUNT_ORDER_NAME);
  const onStorage = (event: StorageEvent) => {
    if (event.key === null || event.key === key) listener();
  };
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", onStorage);
  }
  return () => {
    set?.delete(listener);
    if (set?.size === 0) listenersByMachine.delete(machine);
    if (typeof window !== "undefined" && typeof window.removeEventListener === "function") {
      window.removeEventListener("storage", onStorage);
    }
  };
}

/** Read-only hook returning `accounts` sorted by this browser's saved order for the active machine. */
export function useOrderedAccounts<T extends { id: string }>(accounts: readonly T[]): T[] {
  const machine = useMachine();
  const [storedIds, setStoredIds] = useState<string[]>(() => readAccountOrder(machine));

  useEffect(() => {
    setStoredIds(readAccountOrder(machine));
    return subscribeAccountOrder(machine, () => setStoredIds(readAccountOrder(machine)));
  }, [machine]);

  return useMemo(() => sortAccountsByOrder(accounts, storedIds), [accounts, storedIds]);
}

/**
 * Full read/write ordering hook for Settings › Agents & accounts.
 *
 * Prunes deleted account ids only when this tab's account id set loads or
 * changes (and is not mid-fetch), never in reaction to cross-tab `storage`
 * events where another tab may have already ordered a brand-new account that
 * this tab's cache has not fetched yet. All writes re-read the latest
 * `localStorage` value and merge via `mergeReorderedIds` so concurrent cross-tab
 * additions are preserved in place.
 */
export function useAccountOrder(accounts: readonly Account[], loaded: boolean, isFetching = false) {
  const machine = useMachine();
  const [storedIds, setStoredIds] = useState<string[]>(() => readAccountOrder(machine));

  useEffect(() => {
    setStoredIds(readAccountOrder(machine));
    return subscribeAccountOrder(machine, () => setStoredIds(readAccountOrder(machine)));
  }, [machine]);

  const orderedAccounts = useMemo(() => sortAccountsByOrder(accounts, storedIds), [accounts, storedIds]);
  const accountIdsKey = useMemo(
    () =>
      accounts
        .map((a) => a.id)
        .sort()
        .join("\0"),
    [accounts],
  );
  const lastPrunedKeyRef = useRef<string | null>(null);

  // Prune genuinely deleted ids only when this tab's live account id set loads
  // or changes while settled (not mid-fetch). Intentionally does not depend on
  // `storedIds` so cross-tab `storage` events never prune a newly created id
  // before this tab refetches the server list.
  useEffect(() => {
    if (!loaded || isFetching) return;
    const scopeKey = `${machine}\0${accountIdsKey}`;
    if (lastPrunedKeyRef.current === scopeKey) return;
    lastPrunedKeyRef.current = scopeKey;
    const latest = readAccountOrder(machine);
    if (latest.length === 0) return;
    const present = new Set(accounts.map((a) => a.id));
    const pruned = latest.filter((id) => present.has(id));
    if (pruned.length !== latest.length) {
      setStoredIds(pruned);
      writeAccountOrder(machine, pruned);
    }
  }, [loaded, isFetching, accounts, accountIdsKey, machine]);

  const commitMerged = useCallback(
    (visibleNext: readonly string[]) => {
      const merged = mergeReorderedIds(readAccountOrder(machine), visibleNext);
      setStoredIds(merged);
      writeAccountOrder(machine, merged);
    },
    [machine],
  );

  const setOrder = useCallback(
    (ids: readonly string[]) => {
      commitMerged(ids);
    },
    [commitMerged],
  );

  const reorder = useCallback(
    (fromIndex: number, toIndex: number): string[] => {
      const current = orderedAccounts.map((a) => a.id);
      const next = moveAccountId(current, fromIndex, toIndex);
      if (next.some((id, i) => id !== current[i])) {
        commitMerged(next);
      }
      return next;
    },
    [orderedAccounts, commitMerged],
  );

  const move = useCallback(
    (id: string, delta: -1 | 1): { from: number; to: number; total: number } | null => {
      const current = orderedAccounts.map((a) => a.id);
      const from = current.indexOf(id);
      if (from < 0) return null;
      const to = Math.max(0, Math.min(current.length - 1, from + delta));
      if (to === from) return null;
      const next = moveAccountId(current, from, to);
      commitMerged(next);
      return { from, to, total: current.length };
    },
    [orderedAccounts, commitMerged],
  );

  return { orderedAccounts, reorder, move, setOrder };
}
