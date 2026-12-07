// Browser-local account display ordering (`features/accounts/account-order.ts`):
// new accounts append at the end, deleted ids are pruned, duplicates collapse,
// machine keys isolate local vs remote machines, and corrupted/unavailable
// storage falls back safely to server order.
import assert from "node:assert/strict";
import test from "node:test";
import {
  ACCOUNT_ORDER_NAME,
  mergeReorderedIds,
  moveAccountId,
  parseAccountOrder,
  readAccountOrder,
  reconcileAccountOrder,
  sortAccountsByOrder,
  writeAccountOrder,
} from "../src/features/accounts/account-order.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { machineStorageKey, type KeyValueStorage } from "../src/lib/machines/storage.js";

function memoryStorage(initial: Record<string, string> = {}): KeyValueStorage & { data: Map<string, string> } {
  const data = new Map(Object.entries(initial));
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => void data.set(key, value),
    removeItem: (key) => void data.delete(key),
  };
}

test("parseAccountOrder handles valid arrays, deduplicates, and falls back on corrupted data", () => {
  assert.deepEqual(parseAccountOrder(null), []);
  assert.deepEqual(parseAccountOrder(""), []);
  assert.deepEqual(parseAccountOrder("not json{"), []);
  assert.deepEqual(parseAccountOrder("{}"), []);
  assert.deepEqual(parseAccountOrder("42"), []);
  assert.deepEqual(parseAccountOrder('"a"'), []);
  assert.deepEqual(parseAccountOrder('["a", 123, "", null, "b", "a", "c"]'), ["a", "b", "c"]);
});

test("reconcileAccountOrder and sortAccountsByOrder prune deleted ids and append new accounts at the end", () => {
  const server = [
    { id: "a", label: "Alpha" },
    { id: "b", label: "Beta" },
    { id: "c", label: "Gamma" },
    { id: "d", label: "Delta" },
  ];
  const stored = ["deleted-1", "c", "a", "c", "deleted-2"];
  assert.deepEqual(reconcileAccountOrder(server, stored), ["c", "a", "b", "d"]);
  assert.deepEqual(
    sortAccountsByOrder(server, stored).map((x) => x.label),
    ["Gamma", "Alpha", "Beta", "Delta"],
  );
  // Empty stored order keeps exact server order.
  assert.deepEqual(
    sortAccountsByOrder(server, []).map((x) => x.id),
    ["a", "b", "c", "d"],
  );
});

test("moveAccountId reorders immutably and clamps out-of-range targets", () => {
  const base = ["a", "b", "c"];
  assert.deepEqual(moveAccountId(base, 0, 2), ["b", "c", "a"]);
  assert.deepEqual(moveAccountId(base, 2, 0), ["c", "a", "b"]);
  assert.deepEqual(moveAccountId(base, 0, -5), ["a", "b", "c"]);
  assert.deepEqual(moveAccountId(base, 1, 99), ["a", "c", "b"]);
  assert.deepEqual(base, ["a", "b", "c"], "input array is never mutated");
});

test("readAccountOrder and writeAccountOrder isolate per machine via machineStorageKey and survive broken storage", () => {
  const storage = memoryStorage();
  const remote = "m:device-42" as typeof LOCAL;

  writeAccountOrder(LOCAL, ["b", "a", "b"], storage);
  writeAccountOrder(remote, ["x", "y"], storage);

  assert.equal(
    storage.data.get(machineStorageKey(LOCAL, ACCOUNT_ORDER_NAME)),
    '["b","a"]',
    "local machine writes under rh.settings.accounts-order",
  );
  assert.equal(
    storage.data.get(machineStorageKey(remote, ACCOUNT_ORDER_NAME)),
    '["x","y"]',
    "remote machine writes under its own machine-keyed slot",
  );
  assert.deepEqual(readAccountOrder(LOCAL, storage), ["b", "a"]);
  assert.deepEqual(readAccountOrder(remote, storage), ["x", "y"]);

  // Corrupted value in storage falls back cleanly.
  storage.data.set(machineStorageKey(LOCAL, ACCOUNT_ORDER_NAME), "{broken");
  assert.deepEqual(readAccountOrder(LOCAL, storage), []);

  // Storage that throws (private mode / quota exceeded) never crashes reads or writes.
  const broken: KeyValueStorage = {
    getItem() {
      throw new Error("storage blocked");
    },
    setItem() {
      throw new Error("quota exceeded");
    },
    removeItem() {
      throw new Error("storage blocked");
    },
  };
  assert.equal(readAccountOrder(LOCAL, broken).length, 0);
  assert.doesNotThrow(() => writeAccountOrder(LOCAL, ["a"], broken));
});

test("mergeReorderedIds preserves unknown cross-tab ids in their chosen slots", () => {
  // Another tab added `x` at the front; this tab only knows `[a, b]` and swaps them to `[b, a]`.
  assert.deepEqual(mergeReorderedIds(["x", "a", "b"], ["b", "a"]), ["x", "b", "a"]);
  // Unknown id sitting in the middle stays in its slot while visible ids swap around it.
  assert.deepEqual(mergeReorderedIds(["a", "x", "b"], ["b", "a"]), ["b", "x", "a"]);
  // Deduplicates latestStored and appends visible ids not yet stored.
  assert.deepEqual(mergeReorderedIds(["a", "a", "x"], ["b", "a"]), ["b", "x", "a"]);
  // Empty latest storage falls through cleanly to visibleNext.
  assert.deepEqual(mergeReorderedIds([], ["b", "a"]), ["b", "a"]);
});
