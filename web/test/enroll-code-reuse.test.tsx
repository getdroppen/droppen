// Enrollment code reuse in memory within the same tab, and clear wording when
// unused setup codes hold the remaining AI-device slots (`add-computer.tsx`,
// `enroll-code-cache.ts`).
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
const { generateEnrollCode, formatEnrollCode } = await import("../src/lib/e2e/index.js");
const { AddMachine, pendingCodesLimitText } = await import("../src/features/cloud/add-computer.js");
const { clearCachedEnrollCode, getCachedEnrollCode, rememberEnrollCode } = await import("../src/features/cloud/enroll-code-cache.js");
const { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } = await import("../src/i18n/cloud-devices.js");

type EnrollCode = import("../src/lib/e2e/index.js").EnrollCode;
type CloudAccount = import("../src/lib/hub/account.js").CloudAccount;
type HubLink = import("../src/lib/hub/link.js").HubLink;

const ORIGIN = "https://my.droppen.app";
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

async function until(check: () => boolean, what: string): Promise<void> {
  const end = Date.now() + 3_000;
  while (!check()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await act(async () => sleep(20));
  }
}

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  clearCachedEnrollCode();
  window.localStorage.clear();
  window.sessionStorage.clear();
});

function fakeLink(): HubLink {
  return {
    state: "open",
    presence: new Map(),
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
  lifeSignal?: AbortSignal;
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
    life: opts.lifeSignal ? { signal: opts.lifeSignal } : undefined,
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
    handOverMachineKey: async () => ({ mkEpoch: 1, result: { via: "channel" as const } }),
    handHostKeys: async () => 0,
  } as unknown as CloudAccount;
  return { account, issued, completedWith };
}

async function mount(node: React.ReactElement) {
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18next}>{node}</I18nextProvider>));
}

test("leaving and returning to AddMachine within the same tab reuses the unexpired code in memory and touches no storage", async () => {
  await i18next.changeLanguage("en");
  const { account, issued } = fakeAccount({ accountId: "a-reuse-1" });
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

  // Leave the page and come back.
  await act(async () => root!.unmount());
  root = null;
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-command"]') !== null, "cached code shown");
  assert.equal(issued.length, 1, "did not ask the hub for a second code");
  assert.equal(container.querySelector('[data-testid="enroll-command"]')!.textContent, firstCommand, "reused the exact same code");
});

test("cached code is dropped and zeroed on expiry, use, account stop (sign-out), and account switch", async () => {
  const key = { account: "a-drop-1", deviceId: "d-1", origin: ORIGIN };
  const code = generateEnrollCode(new Uint8Array(16).fill(7));
  const abort = new AbortController();
  rememberEnrollCode(key, code, 10_000, abort.signal);
  assert.ok(getCachedEnrollCode(key, 5_000), "available before expiry");
  // Expired by clock -> dropped.
  assert.equal(getCachedEnrollCode(key, 10_000), null, "dropped once expired");

  // Dropped when account life aborts (sign-out / wipe).
  rememberEnrollCode(key, code, 20_000, abort.signal);
  assert.ok(getCachedEnrollCode(key, 15_000));
  abort.abort();
  assert.equal(getCachedEnrollCode(key, 15_000), null, "dropped on sign-out / account stop");

  // Dropped when switching to another account.
  rememberEnrollCode(key, code, 30_000);
  assert.equal(getCachedEnrollCode({ ...key, account: "a-other" }, 15_000), null, "never given to another account");
  assert.equal(getCachedEnrollCode(key, 15_000), null, "and previous account's code was evicted on switch");

  // Dropped once used to add a machine.
  await i18next.changeLanguage("en");
  let resolveComplete!: (m: { id: string }) => void;
  const { account, issued } = fakeAccount({
    accountId: "a-used-1",
    completeEnrollment: () => new Promise((r) => { resolveComplete = r; }),
  });
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-command"]') !== null, "code shown");
  await act(async () => resolveComplete({ id: "m-new" }));
  await until(() => (container.textContent ?? "").includes("device added: m-new"), "machine added");
  assert.equal(getCachedEnrollCode({ account: "a-used-1", deviceId: account.deviceId, origin: ORIGIN }), null, "evicted once used");
  assert.equal(issued.length, 1);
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

test("409 limit caused by unused setup codes shows a distinct explanation from a genuinely full device list", async () => {
  await i18next.changeLanguage("en");
  // Case 1: 0 of 3 active hosts, hub returns 409 limit because unused codes occupy the slots (no retry_after_ms).
  const pending = fakeAccount({
    accountId: "a-pending-limit",
    activeHosts: 0,
    maxHosts: 3,
    startTimedEnrollment: async () => {
      throw new HubApiError(409, "limit", "limit reached", { limit: { key: "hosts.max", limit: 3, used: 3 } });
    },
  });
  await mount(<AddMachine account={pending.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="plan-limit"]') !== null, "limit alert shown");
  const pendingEl = container.querySelector('[data-testid="plan-limit"]')!;
  assert.equal(pendingEl.getAttribute("data-limit-reason"), "pending-codes");
  assert.match(pendingEl.textContent ?? "", /Unused setup codes are holding the remaining slots/i);
  assert.match(pendingEl.textContent ?? "", /0 of 3 active/);
  assert.doesNotMatch(pendingEl.textContent ?? "", /\b10 minutes\b/i, "never hardcodes minutes when the API gave none");

  // Case 2: 3 of 3 active hosts genuinely full -> standard full-devices sentence.
  await act(async () => root!.unmount());
  root = null;
  const full = fakeAccount({ accountId: "a-full-limit", activeHosts: 3, maxHosts: 3 });
  await mount(<AddMachine account={full.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="plan-limit"]') !== null, "full limit alert shown");
  const fullEl = container.querySelector('[data-testid="plan-limit"]')!;
  assert.equal(fullEl.getAttribute("data-limit-reason"), "full");
  assert.match(fullEl.textContent ?? "", /Limit reached for devices that can run AI \(3\)/);
  assert.doesNotMatch(fullEl.textContent ?? "", /Unused setup codes/i);

  // Case 3: When API provides retryAfterMs, pendingCodesLimitText uses the API's time.
  const t = (key: string, vars?: Record<string, unknown>) => i18next.t(key, vars);
  assert.match(pendingCodesLimitText({ active: 1, limit: 3, retryAfterMs: 4 * 60_000 }, t), /about 4 minutes/);
  assert.match(pendingCodesLimitText({ active: 2, limit: 3, retryAfterMs: 30_000 }, t), /about 1 minute/);
  assert.match(pendingCodesLimitText({ active: 0, limit: 3, retryAfterMs: null }, t), /in a few minutes/);
});

test("pending-codes limit messages are translated in zh-CN, zh-TW, and ja", () => {
  const keys = [
    "Unused setup codes are holding the remaining slots for devices that can run AI ({{active}} of {{limit}} active). They expire in a few minutes and free those slots — try again shortly.",
    "Unused setup codes are holding the remaining slots for devices that can run AI ({{active}} of {{limit}} active). Try again in about 1 minute once they expire.",
    "Unused setup codes are holding the remaining slots for devices that can run AI ({{active}} of {{limit}} active). Try again in about {{minutes}} minutes once they expire.",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": cloudDevicesZhCN, "zh-TW": cloudDevicesZhTW, ja: cloudDevicesJa })) {
    for (const key of keys) {
      const val = (table as Record<string, string>)[key];
      assert.ok(val, `${lang} translates "${key}"`);
      for (const slot of key.match(/\{\{\w+\}\}/g) ?? []) assert.ok(val.includes(slot), `${lang} keeps ${slot}`);
    }
  }
  assert.ok(formatEnrollCode(generateEnrollCode(new Uint8Array(16).fill(1))).startsWith("RH1-"));
});
