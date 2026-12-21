// Remembered host names across the tabs of one browser (`lib/hub/host-names.ts`):
// a sign-out in one tab seals the account in every other, including a tab that
// never named a host or listened for names itself — it writes none back after.
// Two tabs are two loads of the module over one `localStorage`, and the
// seal goes between them by `BroadcastChannel`, as between a browser's tabs.
import assert from "node:assert/strict";
import test from "node:test";
import { MemoryStorage } from "./storage.js";
import { until } from "./stream-fixtures.js";

const shared = new MemoryStorage();
Object.assign(globalThis, { localStorage: shared });

type HostNames = typeof import("../src/lib/hub/host-names.js");
const tab = (name: string): Promise<HostNames> => import(`../src/lib/hub/host-names.ts?tab=${name}`) as Promise<HostNames>;

test("a tab that never named a host hears another tab's sign-out, and writes no names back after it", async () => {
  const quiet = await tab("quiet");
  const signingOut = await tab("signing-out");
  assert.notEqual(quiet, signingOut, "two tabs, each its own load of the module");
  const account = "a-crosstab";
  signingOut.rememberHostName(account, "m-1", "studio");
  assert.equal(shared.getItem(`rh.hub.host-names.${account}`), JSON.stringify({ "m-1": "studio" }));
  signingOut.forgetRememberedHostNames(account);
  assert.equal(shared.getItem(`rh.hub.host-names.${account}`), null);
  // Waited for a while, not forever: a tab that never hears it is what is asserted next.
  await until(() => quiet.isRememberedHostNamesSealed(account), "the quiet tab heard the seal", 2_000).catch(() => undefined);
  assert.equal(quiet.rememberHostName(account, "m-1", "studio"), false, "the quiet tab writes nothing back");
  assert.equal(shared.getItem(`rh.hub.host-names.${account}`), null);
});

test("an account that stopped in this tab writes no names", async () => {
  const names = await tab("stopped");
  const account = "a-stopped";
  assert.equal(names.rememberHostName(account, "m-1", "studio", { gate: { stopped: true } }), false);
  assert.equal(names.rememberHostNames(account, [["m-1", "studio"]], { gate: { stopped: true } }), false);
  assert.equal(shared.getItem(`rh.hub.host-names.${account}`), null);
  assert.equal(names.rememberHostName(account, "m-1", "studio", { gate: { stopped: false } }), true, "a live one does");
});
