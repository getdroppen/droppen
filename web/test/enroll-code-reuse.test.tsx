// Enrollment code reuse in memory within the same tab, confirmation for codes
// proved while away, error recovery, lifecycle cleanup, and clear wording when
// unused setup codes hold the remaining AI-device slots (`add-computer.tsx`,
// `enroll-code-cache.ts`, `plan.tsx`, `sign-out.ts`).
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const i18next = (await import("./i18n-all.js")).default;
const { AccountError } = await import("../src/lib/hub/account.js");
const { HubApiError } = await import("../src/lib/hub/api.js");
const { enrollProof, formatEnrollCode, generateDeviceKeys, generateEnrollCode, hex } = await import("../src/lib/e2e/index.js");
const { AddMachine } = await import("../src/features/cloud/add-computer.js");
const cacheMod = await import("../src/features/cloud/enroll-code-cache.js") as Record<string, unknown>;
const { clearCachedEnrollCode, getCachedEnrollCode, rememberEnrollCode } = cacheMod as typeof import("../src/features/cloud/enroll-code-cache.js");
const planMod = await import("../src/features/cloud/plan.js") as Record<string, unknown>;
const { LimitNote, limitText } = planMod as typeof import("../src/features/cloud/plan.js");
const { signOut, wipeAccountHere } = await import("../src/features/cloud/sign-out.js");
const { FakeKeysHub } = await import("./fake-keys-hub.js");
const { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } = await import("../src/i18n/cloud-devices.js");

type EnrollCode = import("../src/lib/e2e/index.js").EnrollCode;
type CloudAccount = import("../src/lib/hub/account.js").CloudAccount;
type HubLink = import("../src/lib/hub/link.js").HubLink;

const ORIGIN = "https://my.droppen.app";
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

async function until(check: () => boolean, what: string, ms = 6_000): Promise<void> {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}; page says: ${(container.textContent ?? "").slice(0, 200)}`);
    await act(async () => sleep(20));
  }
}

let root: ReturnType<typeof createRoot> | null = null;
async function leave(): Promise<void> {
  await act(async () => root?.unmount());
  root = null;
}

afterEach(async () => {
  await leave();
  clearCachedEnrollCode();
  window.localStorage.clear();
  window.sessionStorage.clear();
});

const shownCode = () => container.querySelector('[data-testid="enroll-command"]')?.textContent?.match(/RH1-[A-Z0-9-]+/i)?.[0] ?? null;

function fakeLink(): HubLink {
  return {
    state: "open",
    presence: new Map(),
    waitOpen: async () => undefined,
    waitPresence: async () => true,
    onControl: () => () => undefined,
    onPresence: () => () => undefined,
    onState: () => () => undefined,
    onRetry: () => () => undefined,
    onClockSkew: () => () => undefined,
  } as unknown as HubLink;
}

function fakeAccount(opts: {
  accountId?: string;
  deviceId?: string;
  activeHosts?: number;
  maxHosts?: number;
  startTimedEnrollment?: () => Promise<{ code: EnrollCode; expiresMs: number | null }>;
  completeEnrollment?: (code: EnrollCode, signal?: AbortSignal) => Promise<{ id: string }>;
  handOverMachineKey?: (id: string) => Promise<{ mkEpoch: number; result: { via: "channel" } }>;
  life?: { signal: AbortSignal };
}) {
  const accountId = opts.accountId ?? "a-enroll-test-1";
  const deviceId = opts.deviceId ?? "d-enroll-dev-1";
  const activeHosts = opts.activeHosts ?? 0;
  const maxHosts = opts.maxHosts ?? 3;
  const issued: EnrollCode[] = [];
  const completedWith: EnrollCode[] = [];
  const hosts = Array.from({ length: activeHosts }, (_, i) => ({ status: { type: "active" }, info: { id: `m-${i}` } }));
  const api = {
    me: async () => ({
      account: accountId,
      email: { address: "test@example.test", verified: true, verification: "off" },
      devices: [],
      machines: [],
      credentials: { password: true, passkeys: 0 },
      plan: {
        id: "free",
        gracePlan: null,
        graceUntilMs: null,
        entitlements: { "hosts.max": maxHosts, "devices.max": 8 },
        usage: { hosts: activeHosts, machines: activeHosts, devices: activeHosts + 1, storageBytes: 0, transfer: null },
      },
      chainV3: { mode: "write", writable: true, waiting: [] },
      signInChanges: [],
    }),
  };
  const account = {
    account: accountId,
    deviceId,
    standing: "active",
    isAdmin: true,
    session: { token: "dev-tok" },
    api,
    life: opts.life,
    chain: { isV3: true, hosts: () => hosts },
    startTimedEnrollment: async () => {
      if (opts.startTimedEnrollment) return opts.startTimedEnrollment();
      const code = generateEnrollCode(new Uint8Array(16).fill(issued.length + 1));
      issued.push(code);
      return { code, expiresMs: Date.now() + 10 * 60_000 };
    },
    completeEnrollment: async (code: EnrollCode, signal?: AbortSignal) => {
      completedWith.push(code);
      if (opts.completeEnrollment) return opts.completeEnrollment(code, signal);
      return new Promise<{ id: string }>((_resolve, reject) => {
        signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true });
      });
    },
    handOverMachineKey: async (id: string) => {
      if (opts.handOverMachineKey) return opts.handOverMachineKey(id);
      return { mkEpoch: 1, result: { via: "channel" as const } };
    },
    handHostKeys: async () => 0,
  } as unknown as CloudAccount;
  return { account, issued, completedWith };
}

async function mount(node: React.ReactElement) {
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18next}>{node}</I18nextProvider>));
}

async function realHubAccount() {
  await i18next.changeLanguage("en");
  const hub = new FakeKeysHub();
  const account = await hub.device();
  await account.createGenesis(false);
  const issued: EnrollCode[] = [];
  const orig = account.startTimedEnrollment.bind(account);
  account.startTimedEnrollment = async () => {
    const r = await orig();
    issued.push({ secret: new Uint8Array(r.code.secret), accountFingerprint: new Uint8Array(r.code.accountFingerprint) });
    return r;
  };
  // Keep the real handOverMachineKey / keyring / mailbox path without waiting 15s for offline machine presence.
  const origHandOver = account.handOverMachineKey.bind(account);
  account.handOverMachineKey = (id, courier) => origHandOver(id, { ...courier, waitOnline: async () => false });
  const prove = async (c: EnrollCode, machine: string, bad = false) => {
    const keys = await generateDeviceKeys();
    hub.machines.set(machine, { sign: hex(keys.signPublic), dh: hex(keys.dhPublic) });
    const proof = bad ? new Uint8Array(32) : await enrollProof(c, account.account, machine, keys.signPublic, keys.dhPublic);
    const token = [...hub.enrollments.keys()].at(-1)!;
    hub.enrollments.set(token, { device: account.deviceId, machine, sign: keys.signPublic, dh: keys.dhPublic, proof });
  };
  return { hub, account, issued, prove };
}

test("leaving and returning to AddMachine within the same tab reuses the unexpired code, preserves its deadline, and touches no storage", async () => {
  await i18next.changeLanguage("en");
  const expiresMs = Date.now() + 3 * 60_000;
  const issued: EnrollCode[] = [];
  const { account } = fakeAccount({
    accountId: "a-reuse-1",
    startTimedEnrollment: async () => {
      const code = generateEnrollCode(new Uint8Array(16).fill(issued.length + 1));
      issued.push(code);
      return { code, expiresMs };
    },
  });
  const link = fakeLink();

  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-command"]') !== null, "first code shown");
  const firstCommand = container.querySelector('[data-testid="enroll-command"]')!.textContent!;
  const formatted = formatEnrollCode(issued[0]!);
  const secretPart = formatted.split("-")[2]!;
  assert.equal(issued.length, 1, "issued once");
  for (const store of [window.localStorage, window.sessionStorage]) {
    for (let i = 0; i < store.length; i++) {
      const k = store.key(i) ?? "";
      const v = store.getItem(k) ?? "";
      assert.doesNotMatch(`${k}=${v}`, new RegExp(`${secretPart}|enroll|RH1-`, "i"), "code and secret never enter browser storage");
    }
  }

  // Leave the page and come back: reuses the exact code and keeps the original ~3-minute deadline (does not restart at 10:00).
  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-command"]') !== null, "cached code shown");
  assert.equal(issued.length, 1, "did not ask the hub for a second code");
  assert.equal(container.querySelector('[data-testid="enroll-command"]')!.textContent, firstCommand, "reused the exact same code");
  const countdown = container.querySelector('[data-testid="enroll-countdown"]')?.textContent ?? "";
  assert.match(countdown, /\b0?[23]:\d\d\b/, `reused code preserves remaining deadline, got: ${countdown}`);
});

test("waiting screen offers a new-code button that drops the cached code and issues a fresh one", async () => {
  await i18next.changeLanguage("en");
  const { account, issued } = fakeAccount({ accountId: "a-wait-new" });
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "first code shown");
  const first = shownCode();
  const btn = container.querySelector<HTMLButtonElement>('[data-testid="enroll-new-code"]');
  assert.ok(btn, "waiting screen exposes a new-code button");
  await act(async () => btn.click());
  await until(() => issued.length === 2 && shownCode() !== null && shownCode() !== first, "second code issued after clicking new code");
  assert.equal(issued.length, 2);
  assert.notEqual(shownCode(), first);
});

test("reused code already proved while away asks before adding: rejecting discards code and issues a new one; confirming adds it", async () => {
  const { account, issued, prove } = await realHubAccount();
  const link = fakeLink();

  // Part 1: stranger proves code while user is away -> returning stops and asks; default focus is NOT on confirm; rejecting drops it.
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "first code shown");
  const first = shownCode();
  await leave();
  await prove(issued[0]!, "m-stranger");
  await sleep(100);
  assert.equal(account.chain?.machine("m-stranger"), undefined, "not added while away");

  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-confirm-away-panel"]') !== null, "away confirmation shown");
  assert.equal(account.chain?.machine("m-stranger"), undefined, "still not added before user confirms");
  assert.match(container.textContent ?? "", /m-stranger/, "names the device that used the code");
  const confirmBtn = container.querySelector<HTMLButtonElement>('[data-testid="enroll-confirm-away"]');
  const rejectBtn = container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]');
  assert.ok(confirmBtn && rejectBtn, "both confirm and reject buttons exist");
  assert.notEqual(document.activeElement, confirmBtn, "confirm must never have default focus");

  // Reject: drops the old code, never adds m-stranger, tells user old command was discarded, issues a fresh code.
  await act(async () => rejectBtn.click());
  await until(() => shownCode() !== null && shownCode() !== first, "fresh code issued after rejecting");
  assert.equal(account.chain?.machine("m-stranger"), undefined, "rejected device is never added to the chain");
  assert.equal(issued.length, 2, "new code issued");
  assert.ok(container.querySelector('[data-testid="enroll-discarded-note"]'), "shows note that previous command was discarded");

  // Part 2: user's own device proves code while away -> returning asks -> confirming adds it to the chain.
  const second = shownCode();
  await leave();
  await prove(issued[1]!, "m-mine");
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-confirm-away-panel"]') !== null, "second away confirmation shown");
  assert.equal(account.chain?.machine("m-mine"), undefined, "not added until confirmed");
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="enroll-confirm-away"]')!.click());
  await until(() => (container.textContent ?? "").includes("device added: m-mine"), "confirmed device added");
  assert.ok(account.chain?.machine("m-mine"), "confirmed device is now in chain");
  assert.notEqual(second, null);
});

test("already-in-chain recovery completes key handover instead of failing with id already used", async () => {
  // E6: user leaves while PUT /v1/keys is in flight (chain already accepted m-1), then returns -> completes cleanly.
  const { hub, account, issued, prove } = await realHubAccount();
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown");

  let releaseKeys!: () => void;
  const heldKeys = new Promise<void>((r) => { releaseKeys = r; });
  let atKeys = false;
  hub.gate = async (req: string) => {
    if (req.startsWith("PUT /v1/keys") && !atKeys) {
      atKeys = true;
      await heldKeys;
    }
  };
  await prove(issued[0]!, "m-1");
  await until(() => atKeys, "key blob upload in flight");
  assert.ok(account.chain?.machine("m-1"), "m-1 is already in the chain");

  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  releaseKeys();
  await until(() => (container.textContent ?? "").includes("device added: m-1"), "completed handover for already-in-chain device");
  assert.equal(issued.length, 1, "reused code to finish handover");
});

test("non-network errors drop the cached code and show a new-code button, while network errors keep the cached code", async () => {
  // E1: invalid proof -> drops cached code, shows error with new-code button; returning issues a fresh code.
  const { account, issued, prove } = await realHubAccount();
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown");
  const first = shownCode();
  await prove(issued[0]!, "m-bad", true);
  await until(() => /does not verify/.test(container.textContent ?? ""), "proof error shown");
  assert.ok(container.querySelector('[data-testid="enroll-new-code"]'), "error view offers a new-code button");
  assert.equal(getCachedEnrollCode({ account: account.account, deviceId: account.deviceId, origin: ORIGIN }), null, "non-network error dropped cached code");

  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null && shownCode() !== first, "fresh code issued after proof error");
  assert.equal(issued.length, 2);

  // Network error keeps the cached code so returning reuses it.
  await leave();
  let failOnce = true;
  const net = fakeAccount({
    accountId: "a-net-err",
    completeEnrollment: async () => {
      if (failOnce) {
        failOnce = false;
        throw new TypeError("Failed to fetch");
      }
      return new Promise(() => undefined);
    },
  });
  await mount(<AddMachine account={net.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-new-code"]') !== null, "network error screen shown");
  assert.ok(getCachedEnrollCode({ account: "a-net-err", deviceId: net.account.deviceId, origin: ORIGIN }), "network error keeps cached code");
  await leave();
  await mount(<AddMachine account={net.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "reused after network error");
  assert.equal(net.issued.length, 1, "reused cached code after network error");
});

test("two quick visits where the first visit's code resolves last do not overwrite the second visit's cached code", async () => {
  await i18next.changeLanguage("en");
  let call = 0;
  let releaseFirst!: () => void;
  const firstHeld = new Promise<void>((r) => { releaseFirst = r; });
  const issued: EnrollCode[] = [];
  const { account } = fakeAccount({
    accountId: "a-race-visit",
    startTimedEnrollment: async () => {
      const mine = ++call;
      const code = generateEnrollCode(new Uint8Array(16).fill(mine + 10));
      issued.push(code);
      if (mine === 1) await firstHeld;
      return { code, expiresMs: Date.now() + 10 * 60_000 };
    },
  });
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => call === 1, "first request started");
  await leave();

  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "second code shown");
  const second = shownCode();
  releaseFirst();
  await act(async () => sleep(60));
  assert.equal(shownCode(), second, "second visit stays on its own code");

  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "third visit shows cached code");
  assert.equal(shownCode(), second, "third visit gets second code, not overwritten by late first code");
});

test("cached code is dropped and zeroed on expiry timer, device mismatch, account switch, key step, 404, AccountLife stop, signOut, and wipeAccountHere", async () => {
  const key = { account: "a-drop-1", deviceId: "d-1", origin: ORIGIN };
  const code = generateEnrollCode(new Uint8Array(16).fill(7));

  // Direct zeroing helper zeroes secret and fingerprint.
  const zeroEnrollCode = cacheMod.zeroEnrollCode as ((c: EnrollCode) => void) | undefined;
  assert.equal(typeof zeroEnrollCode, "function", "zeroEnrollCode is exported");
  const scratch = generateEnrollCode(new Uint8Array(16).fill(9));
  assert.ok(scratch.secret.some((b) => b !== 0));
  zeroEnrollCode!(scratch);
  assert.ok(scratch.secret.every((b) => b === 0), "secret bytes zeroed");
  assert.ok(scratch.accountFingerprint.every((b) => b === 0), "accountFingerprint bytes zeroed");

  // Device mismatch evicts immediately.
  rememberEnrollCode(key, code, Date.now() + 60_000);
  assert.equal(getCachedEnrollCode({ ...key, deviceId: "d-other" }), null, "never given to another device");
  assert.equal(getCachedEnrollCode(key), null, "evicted on device mismatch");

  // Account mismatch evicts immediately.
  rememberEnrollCode(key, code, Date.now() + 60_000);
  assert.equal(getCachedEnrollCode({ ...key, account: "a-other" }), null, "never given to another account");
  assert.equal(getCachedEnrollCode(key), null, "evicted on account switch");

  // Expiry timer clears automatically without another lookup before deadline.
  rememberEnrollCode(key, code, Date.now() + 45);
  assert.ok(getCachedEnrollCode(key, Date.now()), "present before deadline");
  await sleep(90);
  // Even passing a past `now` returns null because the timer already cleared `active`.
  assert.equal(getCachedEnrollCode(key, 0), null, "expiry timer evicted entry automatically");

  // Real AccountLife wired into AddMachine clears cache when account stops.
  const realForLife = await realHubAccount();
  await mount(<AddMachine account={realForLife.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown for AccountLife test");
  const realKey = { account: realForLife.account.account, deviceId: realForLife.account.deviceId, origin: ORIGIN };
  assert.ok(getCachedEnrollCode(realKey), "cached while AccountLife active");
  realForLife.account.life.stop();
  assert.equal(getCachedEnrollCode(realKey), null, "cleared when AccountLife stops");
  await leave();

  // wipeAccountHere clears cached code.
  rememberEnrollCode(key, code, Date.now() + 60_000);
  await wipeAccountHere({ wipe: async () => "ended" });
  assert.equal(getCachedEnrollCode(key), null, "wipeAccountHere clears cached code");

  // signOut clears cached code.
  rememberEnrollCode(key, code, Date.now() + 60_000);
  await signOut(undefined, undefined, { replace: () => undefined, dropPush: async () => undefined });
  assert.equal(getCachedEnrollCode(key), null, "signOut clears cached code");

  // Step "key" clears cache before handOverMachineKey resolves.
  let resolveComplete!: (m: { id: string }) => void;
  let resolveKey!: () => void;
  const keyStep = fakeAccount({
    accountId: "a-key-step",
    completeEnrollment: () => new Promise((r) => { resolveComplete = r; }),
    handOverMachineKey: () => new Promise((r) => { resolveKey = () => r({ mkEpoch: 1, result: { via: "channel" } }); }),
  });
  await mount(<AddMachine account={keyStep.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown for key step test");
  await act(async () => resolveComplete({ id: "m-key" }));
  await until(() => container.querySelector('[data-testid="enroll-code"]')?.getAttribute("data-state") === "key", "entered key step");
  assert.equal(getCachedEnrollCode({ account: "a-key-step", deviceId: keyStep.account.deviceId, origin: ORIGIN }), null, "cache cleared as soon as key step begins");
  await act(async () => resolveKey());
  await until(() => (container.textContent ?? "").includes("device added: m-key"), "machine added");
  await leave();

  // Reused code encountering 404 from hub clears cache and shows expired view.
  let fail404 = false;
  const reuse404 = fakeAccount({
    accountId: "a-404-reuse",
    completeEnrollment: async (_code, signal) => {
      if (fail404) throw new HubApiError(404, "not_found", "not found");
      return new Promise((_r, reject) => signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true }));
    },
  });
  await mount(<AddMachine account={reuse404.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code cached before 404");
  await leave();
  fail404 = true;
  await mount(<AddMachine account={reuse404.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-expired"]') !== null, "expired view shown on reused 404");
  assert.equal(getCachedEnrollCode({ account: "a-404-reuse", deviceId: reuse404.account.deviceId, origin: ORIGIN }), null, "evicted on reused 404");
});

test("cached code that the hub reports expired is evicted and shows expired view", async () => {
  await i18next.changeLanguage("en");
  const { account } = fakeAccount({
    accountId: "a-exp-hub",
    completeEnrollment: async () => {
      throw new AccountError("expired", "the enrollment code expired");
    },
  });
  await mount(<AddMachine account={account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-expired"]') !== null, "expired view shown");
  assert.equal(getCachedEnrollCode({ account: "a-exp-hub", deviceId: account.deviceId, origin: ORIGIN }), null, "evicted when hub reports expired");
});

test("409 limit caused by unused setup codes uses hit.used and works in both AddMachine and shared LimitNote/limitText", async () => {
  await i18next.changeLanguage("en");
  // Realistic Hub 409: used is active hosts (0), limit is 3.
  const pending = fakeAccount({
    accountId: "a-pending-limit",
    activeHosts: 0,
    maxHosts: 3,
    startTimedEnrollment: async () => {
      throw new HubApiError(409, "limit", "limit reached", { limit: { key: "hosts.max", limit: 3, used: 0 } });
    },
  });
  await mount(<AddMachine account={pending.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="plan-limit"]') !== null, "limit alert shown");
  const pendingEl = container.querySelector('[data-testid="plan-limit"]')!;
  assert.equal(pendingEl.getAttribute("data-limit-reason"), "pending-codes");
  assert.match(pendingEl.textContent ?? "", /Unused setup codes are holding the remaining slots/i);
  assert.match(pendingEl.textContent ?? "", /0 of 3 active/);
  assert.doesNotMatch(pendingEl.textContent ?? "", /\b10 minutes\b/i, "never hardcodes minutes");

  // Full list (3 of 3 active) -> standard full-devices sentence.
  await leave();
  const full = fakeAccount({ accountId: "a-full-limit", activeHosts: 3, maxHosts: 3 });
  await mount(<AddMachine account={full.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="plan-limit"]') !== null, "full limit alert shown");
  const fullEl = container.querySelector('[data-testid="plan-limit"]')!;
  assert.equal(fullEl.getAttribute("data-limit-reason"), "full");
  assert.match(fullEl.textContent ?? "", /Limit reached for devices that can run AI \(3\)/);
  assert.doesNotMatch(fullEl.textContent ?? "", /Unused setup codes/i);

  // Shared LimitNote (used by LinkPopup too) automatically distinguishes pending codes from full list via hit.used < hit.limit.
  await leave();
  await mount(<LimitNote hit={{ key: "hosts.max", limit: 3, used: 1 }} />);
  const sharedEl = container.querySelector('[data-testid="plan-limit"]')!;
  assert.equal(sharedEl.getAttribute("data-limit-reason"), "pending-codes");
  assert.match(sharedEl.textContent ?? "", /1 of 3 active/);
  const t = (key: string, vars?: Record<string, unknown>) => i18next.t(key, vars);
  assert.match(limitText({ key: "hosts.max", limit: 3, used: 0 }, t), /Unused setup codes are holding/);
  assert.equal(limitText({ key: "hosts.max", limit: 3, used: 3 }, t), "Limit reached for devices that can run AI (3)");
});

test("enrollment safety and pending-codes messages are translated in zh-CN, zh-TW, and ja", () => {
  const keys = [
    "Unused setup codes are holding the remaining slots for devices that can run AI ({{active}} of {{limit}} active). They expire in a few minutes and free those slots — try again shortly.",
    "A device used this code while you were away. Is it yours?",
    "Device: {{id}}",
    "Yes, add it",
    "Not mine — get a new code",
    "The previous command was discarded and that device was not added. Here is a new code.",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": cloudDevicesZhCN, "zh-TW": cloudDevicesZhTW, ja: cloudDevicesJa })) {
    const dict = table as Record<string, string>;
    for (const key of keys) {
      const val = dict[key];
      assert.ok(val, `${lang} translates "${key}"`);
      for (const slot of key.match(/\{\{\w+\}\}/g) ?? []) assert.ok(val.includes(slot), `${lang} keeps ${slot}`);
    }
    // Unused retry-after minute strings must be removed.
    assert.equal(
      dict["Unused setup codes are holding the remaining slots for devices that can run AI ({{active}} of {{limit}} active). Try again in about 1 minute once they expire."],
      undefined,
      `${lang} drops unused 1-minute string`,
    );
    assert.equal(
      dict["Unused setup codes are holding the remaining slots for devices that can run AI ({{active}} of {{limit}} active). Try again in about {{minutes}} minutes once they expire."],
      undefined,
      `${lang} drops unused N-minutes string`,
    );
  }
});
