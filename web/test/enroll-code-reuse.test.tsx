// Enrollment code reuse in memory within the same tab, confirmation for codes
// proved while away, in-flight commit coordination, error recovery, lifecycle
// cleanup, and clear wording when unused one-time codes hold the remaining
// AI-device slots (`add-computer.tsx`, `enroll-code-cache.ts`, `plan.tsx`,
// `sign-out.ts`, `enrollment.ts`, `chain-sync.ts`).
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
const { clearCachedEnrollCode, getCachedEnrollCode, getEnrollCommit, rememberEnrollCode, trackEnrollCommit, zeroEnrollCode } = cacheMod as typeof import("../src/features/cloud/enroll-code-cache.js");
const { LimitNote, limitText } = await import("../src/features/cloud/plan.js");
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
    if (Date.now() > end) throw new Error(`timed out: ${what}; page says: ${(container.textContent ?? "").slice(0, 240)}`);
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
    chain: { isV3: true, hosts: () => hosts, machine: () => undefined },
    sync: async () => 0,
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
    return keys;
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

  // Leave the page and come back: reuses the exact code and keeps the original ~3-minute deadline.
  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-command"]') !== null, "cached code shown");
  assert.equal(issued.length, 1, "did not ask the hub for a second code");
  assert.equal(container.querySelector('[data-testid="enroll-command"]')!.textContent, firstCommand, "reused the exact same code");
  const countdown = container.querySelector('[data-testid="enroll-countdown"]')?.textContent ?? "";
  assert.match(countdown, /\b0?[23]:\d\d\b/, `reused code preserves remaining deadline, got: ${countdown}`);
});

test("waiting screen new-code button drops the cached code, notes that the previous command was discarded, and issues a fresh one", async () => {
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
  assert.match(container.querySelector('[data-testid="enroll-discarded-note"]')?.textContent ?? "", /previous command was discarded/i);
});

test("reused code already proved while away asks with ID verification hint and default focus on reject; rejecting discards even on limit; confirming adds it", async () => {
  const { account, issued, prove } = await realHubAccount();
  const link = fakeLink();

  // Stranger proves code while user is away -> returning stops and asks; default focus is strictly on reject button.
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
  assert.match(container.textContent ?? "", /m-stranger/, "names the device ID that used the code");
  assert.match(
    container.querySelector('[data-testid="enroll-confirm-away-hint"]')?.textContent ?? "",
    /command output/i,
    "explains how to match the device ID against the command output",
  );
  const confirmBtn = container.querySelector<HTMLButtonElement>('[data-testid="enroll-confirm-away"]');
  const rejectBtn = container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]');
  assert.ok(confirmBtn && rejectBtn, "both confirm and reject buttons exist");
  assert.equal(document.activeElement, rejectBtn, "default focus is on reject button so Enter cannot approve");

  // Reject: drops the old code, never adds m-stranger, tells user old command was discarded, issues a fresh code.
  await act(async () => rejectBtn.click());
  await until(() => shownCode() !== null && shownCode() !== first, "fresh code issued after rejecting");
  assert.equal(account.chain?.machine("m-stranger"), undefined, "rejected device is never added to the chain");
  assert.equal(issued.length, 2, "new code issued");
  assert.match(container.querySelector('[data-testid="enroll-discarded-note"]')?.textContent ?? "", /not added/i);

  // User's own device proves second code while away -> confirming adds it to the chain.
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

  // Rejecting when the hub has no room for a new code still displays the discarded notice above the limit banner.
  await leave();
  const limitCase = await realHubAccount();
  await mount(<AddMachine account={limitCase.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown before limit reject");
  await leave();
  await limitCase.prove(limitCase.issued[0]!, "m-limit-away");
  await mount(<AddMachine account={limitCase.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-confirm-away-panel"]') !== null, "away confirm before limit");
  limitCase.account.startTimedEnrollment = async () => {
    throw new HubApiError(409, "limit", "limit reached", { limit: { key: "hosts.max", limit: 3, used: 0 } });
  };
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]')!.click());
  await until(() => container.querySelector('[data-testid="plan-limit"]') !== null, "limit banner shown after reject");
  assert.ok(container.querySelector('[data-testid="enroll-discarded-note"]'), "discarded notice still shown on limit screen");

  // Rejecting when issuing a fresh code fails with a general error still displays the discarded notice on the error screen.
  await leave();
  const errCase = await realHubAccount();
  await mount(<AddMachine account={errCase.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown before error reject");
  await leave();
  await errCase.prove(errCase.issued[0]!, "m-err-away");
  await mount(<AddMachine account={errCase.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-confirm-away-panel"]') !== null, "away confirm before error");
  errCase.account.startTimedEnrollment = async () => {
    throw new Error("hub temporarily unavailable");
  };
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]')!.click());
  await until(() => container.querySelector('[data-testid="enroll-new-code"]') !== null && container.querySelector('[data-testid="enroll-confirm-away-panel"]') === null, "error screen shown after reject");
  assert.match(container.querySelector('[data-testid="enroll-discarded-note"]')?.textContent ?? "", /not added/i, "discarded notice shown on error screen after reject");
});

test("leaving while chain append is in flight waits for the in-flight commit on return instead of asking and lying", async () => {
  const { hub, account, issued, prove } = await realHubAccount();
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown");

  let releaseChain!: () => void;
  const heldChain = new Promise<void>((r) => { releaseChain = r; });
  let atChain = false;
  hub.gate = async (req: string) => {
    if (req.startsWith("POST /v1/chain") && !atChain) {
      atChain = true;
      await heldChain;
    }
  };
  await prove(issued[0]!, "m-midway");
  await until(() => atChain, "chain append in flight");
  assert.equal(container.querySelector('[data-testid="enroll-code"]')?.getAttribute("data-state"), "adding", "page shows adding while writing chain");

  // Leave and immediately return while POST /v1/chain is still in flight.
  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await act(async () => sleep(120));
  assert.equal(container.querySelector('[data-testid="enroll-confirm-away-panel"]'), null, "does not ask while previous commit is still in flight");

  releaseChain();
  await until(() => (container.textContent ?? "").includes("device added: m-midway"), "finishes adding once in-flight commit lands");
  assert.ok(account.chain?.machine("m-midway"), "device is in chain");
});

test("rejecting after device already joined chain reports honestly and offers My devices instead of claiming not added", async () => {
  const { hub, account, issued, prove } = await realHubAccount();
  const link = fakeLink();
  let doneClicks = 0;
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => void doneClicks++} />);
  await until(() => shownCode() !== null, "code shown");
  await leave();
  await prove(issued[0]!, "m-raced");

  // Mount returning visit so confirmation appears.
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => void doneClicks++} />);
  await until(() => container.querySelector('[data-testid="enroll-confirm-away-panel"]') !== null, "away confirm shown");

  // Meanwhile m-raced lands in the hub's chain (e.g. from another device or an earlier in-flight write).
  await account.completeEnrollment(issued[0]!, undefined, 10, undefined, { writable: true, admin: false });
  let syncedCount = 0;
  const origSync = account.sync.bind(account);
  account.sync = async () => {
    syncedCount++;
    return origSync();
  };

  // User clicks reject: page syncs chain, sees m-raced is already in chain, reports honestly.
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]')!.click());
  await until(() => container.querySelector('[data-testid="enroll-already-added"]') !== null, "already-added warning shown");
  assert.equal(syncedCount, 1, "synced chain before deciding what to report");
  assert.equal(container.querySelector('[data-testid="enroll-discarded-note"]'), null, "never claims device was not added");
  assert.match(container.textContent ?? "", /m-raced/);
  const devicesBtn = container.querySelector<HTMLButtonElement>('[data-testid="enroll-open-devices"]');
  assert.ok(devicesBtn, "offers direct link to My devices");
  await act(async () => devicesBtn.click());
  assert.equal(doneClicks, 1, "My devices button calls onDone");
});

test("rejecting when chain sync fails reports uncertainty rather than claiming the device was not added", async () => {
  const { account, issued, prove } = await realHubAccount();
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown");
  await leave();
  await prove(issued[0]!, "m-unsynced");
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="enroll-confirm-away-panel"]') !== null, "away confirm shown");

  let releaseSync!: () => void;
  account.sync = () =>
    new Promise<number>((_resolve, reject) => {
      releaseSync = () => reject(new TypeError("network offline"));
    });
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]')!.click());
  assert.equal(container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]')?.disabled, true, "reject button disabled while syncing chain");
  assert.equal(container.querySelector<HTMLButtonElement>('[data-testid="enroll-confirm-away"]')?.disabled, true, "confirm button disabled while syncing chain");
  releaseSync();
  await until(() => container.querySelector('[data-testid="enroll-sync-uncertain"]') !== null, "uncertainty notice shown when sync fails");
  assert.equal(container.querySelector('[data-testid="enroll-discarded-note"]'), null, "never claims not added when sync failed");
});

test("hung in-flight commit and hung reject sync time out to the uncertain screen, and clearing the code stops waiting immediately", async () => {
  // 1. Hung in-flight commit times out after waitMs to syncUncertain naming the device; clicking new code clears pendingCommit and issues a fresh code.
  const c1 = await realHubAccount();
  const link1 = fakeLink();
  const AddWithWait = AddMachine as unknown as React.FC<{ account: CloudAccount; link: HubLink; origin: string; onDone: () => void; waitMs?: number }>;
  await mount(<AddWithWait account={c1.account} link={link1} origin={ORIGIN} onDone={() => undefined} waitMs={150} />);
  await until(() => shownCode() !== null, "first code shown");
  let atChain = false;
  c1.hub.gate = async (req: string) => {
    if (req.startsWith("POST /v1/chain") && !atChain) {
      atChain = true;
      await new Promise(() => undefined);
    }
  };
  await c1.prove(c1.issued[0]!, "m-hung-write");
  await until(() => atChain, "chain write hung");
  await leave();

  await mount(<AddWithWait account={c1.account} link={link1} origin={ORIGIN} onDone={() => undefined} waitMs={150} />);
  await until(() => container.querySelector('[data-testid="enroll-sync-uncertain"]') !== null, "timed out hung commit to uncertain view", 1_000);
  assert.match(container.textContent ?? "", /m-hung-write/, "uncertain screen names the in-flight device ID");
  assert.ok(container.querySelector('[data-testid="enroll-open-devices"]'), "uncertain screen offers My devices button");
  const newCodeBtn = container.querySelector<HTMLButtonElement>('[data-testid="enroll-new-code"]');
  assert.ok(newCodeBtn, "uncertain screen offers new code button");
  await act(async () => newCodeBtn.click());
  await until(() => shownCode() !== null && c1.issued.length === 2, "new code drops pendingCommit and starts fresh", 1_500);
  assert.equal(getEnrollCommit({ account: c1.account.account, deviceId: c1.account.deviceId, origin: ORIGIN }), null, "pendingCommit cleared by new code");
  await leave();
  clearCachedEnrollCode();

  // 2. Code expiring / cache clearing while the returned page is waiting stops the open page immediately without waiting for waitMs.
  const c2 = await realHubAccount();
  const link2 = fakeLink();
  await mount(<AddWithWait account={c2.account} link={link2} origin={ORIGIN} onDone={() => undefined} waitMs={20_000} />);
  await until(() => shownCode() !== null, "code shown for expiry-while-waiting");
  let atChain2 = false;
  c2.hub.gate = async (req: string) => {
    if (req.startsWith("POST /v1/chain") && !atChain2) {
      atChain2 = true;
      await new Promise(() => undefined);
    }
  };
  await c2.prove(c2.issued[0]!, "m-expiring-wait");
  await until(() => atChain2, "second chain write hung");
  await leave();
  await mount(<AddWithWait account={c2.account} link={link2} origin={ORIGIN} onDone={() => undefined} waitMs={20_000} />);
  await until(() => container.querySelector('[data-testid="enroll-code"]')?.getAttribute("data-state") === "adding", "returned page waiting on commit");
  await act(async () => clearCachedEnrollCode());
  await until(() => container.querySelector('[data-testid="enroll-sync-uncertain"]') !== null, "cache clear stopped waiting page immediately", 1_000);
  await leave();
  clearCachedEnrollCode();

  // 3. Hung chain sync after clicking Not mine times out after waitMs to syncUncertain with both buttons enabled.
  const c3 = await realHubAccount();
  const link3 = fakeLink();
  await mount(<AddWithWait account={c3.account} link={link3} origin={ORIGIN} onDone={() => undefined} waitMs={150} />);
  await until(() => shownCode() !== null, "code shown for hung reject sync");
  await leave();
  await c3.prove(c3.issued[0]!, "m-hung-sync");
  await mount(<AddWithWait account={c3.account} link={link3} origin={ORIGIN} onDone={() => undefined} waitMs={150} />);
  await until(() => container.querySelector('[data-testid="enroll-confirm-away-panel"]') !== null, "away confirm shown");
  c3.account.sync = () => new Promise<number>(() => undefined);
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="enroll-reject-away"]')!.click());
  await until(() => container.querySelector('[data-testid="enroll-sync-uncertain"]') !== null, "hung reject sync timed out to uncertain view", 1_000);
  assert.ok(container.querySelector('[data-testid="enroll-open-devices"]'));
  assert.ok(container.querySelector('[data-testid="enroll-new-code"]'));
});

test("returning with an unused code shows the code immediately even while chain sync hangs", async () => {
  const { hub, account } = await realHubAccount();
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "first code shown");
  const first = shownCode();
  await leave();

  hub.gate = async (req: string) => {
    if (req.startsWith("GET /v1/chain")) await new Promise(() => undefined);
  };
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() === first, "cached code shown immediately while chain sync hangs", 800);
  assert.ok(container.querySelector('[data-testid="enroll-new-code"]'), "new-code button is available immediately");
});

test("device added in background after leaving clears its own cached code so removing it and returning issues a fresh code", async () => {
  const { hub, account, issued, prove } = await realHubAccount();
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "first code shown");
  const first = shownCode();

  let releaseChain!: () => void;
  const heldChain = new Promise<void>((r) => { releaseChain = r; });
  let atChain = false;
  hub.gate = async (req: string) => {
    if (req.startsWith("POST /v1/chain") && !atChain) {
      atChain = true;
      await heldChain;
    }
  };
  await prove(issued[0]!, "m-bg-removed");
  await until(() => atChain, "chain write in flight");
  await leave();

  // Let the background write and handover finish while away.
  releaseChain();
  const key = { account: account.account, deviceId: account.deviceId, origin: ORIGIN };
  await until(() => account.chain?.machine("m-bg-removed") !== undefined && getCachedEnrollCode(key) === null, "background completion cleared its own cached code", 3_000);

  // Remove the device from the account, then return to AddMachine: must issue a fresh code instead of asking about the removed device.
  const courier = {
    waitOnline: async () => false,
    postInChannel: async () => { throw new Error("offline"); },
    mail: async () => undefined,
  };
  await account.removeDevice("m-bg-removed", () => courier);
  assert.equal(account.chain?.machine("m-bg-removed"), undefined, "device removed from chain");

  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null && shownCode() !== first, "fresh code issued after removed background device");
  assert.equal(container.querySelector('[data-testid="enroll-confirm-away-panel"]'), null, "never asks about already-removed device");
  assert.equal(issued.length, 2, "issued a second code");
});

test("returning with a reused code syncs the chain first so a lost chain-append reply finishes key handover cleanly without an internal error", async () => {
  const { hub, account, issued, prove } = await realHubAccount();
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "code shown");

  // Hub commits the chain append, then drops the reply before the page hears back.
  let dropOnce = true;
  hub.afterAppend = async () => {
    if (dropOnce) {
      dropOnce = false;
      throw new TypeError("Failed to fetch");
    }
  };
  await prove(issued[0]!, "m-lost-reply");
  await until(() => container.querySelector('[data-testid="enroll-new-code"]') !== null && container.querySelector('[data-testid="enroll-code"]') === null, "network error shown after lost reply");
  assert.ok(hub.state?.machine("m-lost-reply"), "hub accepted the chain append");
  assert.equal(account.chain?.machine("m-lost-reply"), undefined, "page local chain is still stale");

  // Returning syncs the chain first and hands over the key instead of failing with an untranslated already-used chain error.
  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => (container.textContent ?? "").includes("device added: m-lost-reply"), "finished key handover cleanly after syncing chain");
  assert.doesNotMatch(container.textContent ?? "", /already used|chain would not take/i);
  assert.ok(account.chain?.machine("m-lost-reply"), "local chain now includes m-lost-reply");
});

test("a late-finishing earlier round does not clear a newer round's cached code, and a rejecting tracked commit leaves no unhandled rejection", async () => {
  // 1. Late key handover completion from round 1 must not drop round 2's cached code.
  let call = 0;
  let releaseFirstHandOver!: () => void;
  const firstHandOverHeld = new Promise<void>((r) => { releaseFirstHandOver = r; });
  let resolveFirstComplete!: (m: { id: string }) => void;
  const { account, issued } = fakeAccount({
    accountId: "a-late-handover",
    completeEnrollment: (_code, signal) => {
      if (++call === 1) return new Promise((r) => { resolveFirstComplete = r; });
      return new Promise((_r, reject) => signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true }));
    },
    handOverMachineKey: async () => {
      await firstHandOverHeld;
      return { mkEpoch: 1, result: { via: "channel" } };
    },
  });
  const link = fakeLink();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "first code shown");
  const first = shownCode();
  await act(async () => resolveFirstComplete({ id: "m-first" }));
  await until(() => container.querySelector('[data-testid="enroll-code"]')?.getAttribute("data-state") === "key", "round 1 entered key step");

  // Leave while round 1's key handover is still pending, return and get round 2's code.
  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null && shownCode() !== first, "second code shown");
  const second = shownCode();

  // Round 1 finishes its handover while round 2 is active.
  releaseFirstHandOver();
  await act(async () => sleep(80));
  const key = { account: account.account, deviceId: account.deviceId, origin: ORIGIN };
  assert.ok(getCachedEnrollCode(key), "round 2's cached code survived round 1 completion");

  await leave();
  await mount(<AddMachine account={account} link={link} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "third visit shows code");
  assert.equal(shownCode(), second, "returning still reuses round 2's code instead of issuing a third");
  assert.equal(issued.length, 2, "only two codes issued");

  // 2. Late key step after round 1 already left must not clear round 2's cached code either.
  await leave();
  clearCachedEnrollCode();
  let call2 = 0;
  let resolveComplete2!: (m: { id: string }) => void;
  let releaseHandOver2!: () => void;
  const handOver2Held = new Promise<void>((r) => { releaseHandOver2 = r; });
  const lateKey = fakeAccount({
    accountId: "a-late-key-step",
    completeEnrollment: (_code, signal) => {
      if (++call2 === 1) return new Promise((r) => { resolveComplete2 = r; });
      return new Promise((_r, reject) => signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true }));
    },
    handOverMachineKey: async () => {
      await handOver2Held;
      return { mkEpoch: 1, result: { via: "channel" } };
    },
  });
  await mount(<AddMachine account={lateKey.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "first code shown for late key step");
  await leave();
  clearCachedEnrollCode();
  await mount(<AddMachine account={lateKey.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => shownCode() !== null, "second code shown for late key step");
  const secondKeyCode = shownCode();
  await act(async () => resolveComplete2({ id: "m-late-key" }));
  await act(async () => sleep(60));
  const lateKeyCache = { account: lateKey.account.account, deviceId: lateKey.account.deviceId, origin: ORIGIN };
  assert.ok(getCachedEnrollCode(lateKeyCache), "round 2 cached code survived round 1 entering key step after abort");
  releaseHandOver2();
  await act(async () => sleep(60));
  assert.ok(getCachedEnrollCode(lateKeyCache), "round 2 cached code survived round 1 finishing after abort");
  assert.equal(shownCode(), secondKeyCode);

  // 3. trackEnrollCommit with a rejecting promise must not trigger an unhandledRejection.
  const unhandled: unknown[] = [];
  const onUnhandled = (err: unknown) => { unhandled.push(err); };
  process.on("unhandledRejection", onUnhandled);
  try {
    const rejecting = Promise.reject(new Error("commit failed"));
    trackEnrollCommit(key, "m-fail", rejecting);
    await rejecting.catch(() => undefined);
    await sleep(30);
    assert.equal(getEnrollCommit(key), null, "failed tracked commit cleared itself");
    assert.equal(unhandled.length, 0, "no unhandled rejection from trackEnrollCommit");
  } finally {
    process.off("unhandledRejection", onUnhandled);
  }
});

test("enrollment safety invariants: abort after confirmation prevents commit, key mismatch is not treated as already added, and appendWaitingFor respects abort signal", async () => {
  // 1. Aborting signal before confirmProved resolves true must never start commit or write to chain.
  const c1 = await realHubAccount();
  const { code: code1 } = await c1.account.startTimedEnrollment();
  await c1.prove(code1, "m-aborted");
  const abort1 = new AbortController();
  let commitStarted = false;
  await assert.rejects(
    () =>
      c1.account.completeEnrollment(code1, abort1.signal, 10, undefined, {
        writable: true,
        admin: false,
        onCommit: () => {
          commitStarted = true;
        },
        confirmProved: async () => {
          abort1.abort();
          return true;
        },
      }),
    /abort/i,
  );
  assert.equal(commitStarted, false, "aborted confirmation never enters commit phase");
  assert.equal(c1.account.chain?.machine("m-aborted"), undefined, "aborted confirmation never commits to chain");

  // 2. Existing machine in chain with same ID but different keys must NOT be treated as already added.
  const c2 = await realHubAccount();
  const { code: code2a } = await c2.account.startTimedEnrollment();
  await c2.prove(code2a, "m-same-id");
  await c2.account.completeEnrollment(code2a, undefined, 10, undefined, { writable: true, admin: false });
  assert.ok(c2.account.chain?.machine("m-same-id"), "first keys are in chain");

  const { code: code2b } = await c2.account.startTimedEnrollment();
  await c2.prove(code2b, "m-same-id"); // generates brand new keys for the same ID
  let asked = false;
  await assert.rejects(
    () =>
      c2.account.completeEnrollment(code2b, undefined, 10, undefined, {
        writable: true,
        admin: false,
        confirmProved: async () => {
          asked = true;
          return false;
        },
      }),
    /declined/,
    "different keys for same machine ID must not bypass confirmation or be treated as already in chain",
  );
  assert.equal(asked, true, "confirmation was invoked when keys differed");

  // 3. appendWaitingFor stops retrying 409 chain_v3_not_ready as soon as abort signal fires.
  const c3 = await realHubAccount();
  const { code: code3 } = await c3.account.startTimedEnrollment();
  await c3.prove(code3, "m-v3-wait");
  let attempts = 0;
  const origAppend = c3.account.api.appendChain.bind(c3.account.api);
  c3.account.api.appendChain = async (...args) => {
    attempts++;
    if (attempts === 1) {
      throw new HubApiError(409, "chain_v3_not_ready", "waiting for host", { waitingHosts: ["m-v3-wait"] });
    }
    return origAppend(...args);
  };
  const abort3 = new AbortController();
  const pending = c3.account.completeEnrollment(code3, abort3.signal, 10, undefined, {
    writable: true,
    admin: false,
    wait: { forMs: 5_000, everyMs: 500 },
  });
  await until(() => attempts === 1, "first append attempt hit 409 chain_v3_not_ready");
  abort3.abort();
  await assert.rejects(() => pending, /abort/i);
  await sleep(600);
  assert.equal(attempts, 1, "did not retry appendWaitingFor after signal aborted");
});

test("already-in-chain recovery completes key handover instead of failing with id already used", async () => {
  // Leaving while PUT /v1/keys is in flight (chain already accepted m-1), then returning completes cleanly.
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
  // Invalid proof drops cached code and shows error with new-code button; returning issues a fresh code.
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
  const scratch = generateEnrollCode(new Uint8Array(16).fill(9));
  assert.ok(scratch.secret.some((b) => b !== 0));
  zeroEnrollCode(scratch);
  assert.ok(scratch.secret.every((b) => b === 0), "secret bytes zeroed");
  assert.ok(scratch.accountFingerprint.every((b) => b === 0), "accountFingerprint bytes zeroed");

  // clearCachedEnrollCode clears any tracked in-flight commit as well.
  trackEnrollCommit(key, "m-tracked", new Promise(() => undefined));
  assert.equal(getEnrollCommit(key)?.machine, "m-tracked");
  clearCachedEnrollCode();
  assert.equal(getEnrollCommit(key), null, "clearCachedEnrollCode drops pendingCommit");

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

test("409 limit caused by unused one-time codes uses hit.used and works in both AddMachine and shared LimitNote/limitText", async () => {
  await i18next.changeLanguage("en");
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
  assert.match(pendingEl.textContent ?? "", /Unused one-time codes are holding the remaining slots/i);
  assert.match(pendingEl.textContent ?? "", /0 of 3 active/);
  assert.doesNotMatch(pendingEl.textContent ?? "", /\b10 minutes\b/i, "never hardcodes minutes");

  await leave();
  const full = fakeAccount({ accountId: "a-full-limit", activeHosts: 3, maxHosts: 3 });
  await mount(<AddMachine account={full.account} link={fakeLink()} origin={ORIGIN} onDone={() => undefined} />);
  await until(() => container.querySelector('[data-testid="plan-limit"]') !== null, "full limit alert shown");
  const fullEl = container.querySelector('[data-testid="plan-limit"]')!;
  assert.equal(fullEl.getAttribute("data-limit-reason"), "full");
  assert.match(fullEl.textContent ?? "", /Limit reached for devices that can run AI \(3\)/);
  assert.doesNotMatch(fullEl.textContent ?? "", /Unused one-time codes/i);

  await leave();
  await mount(<LimitNote hit={{ key: "hosts.max", limit: 3, used: 1 }} />);
  const sharedEl = container.querySelector('[data-testid="plan-limit"]')!;
  assert.equal(sharedEl.getAttribute("data-limit-reason"), "pending-codes");
  assert.match(sharedEl.textContent ?? "", /1 of 3 active/);
  const t = (key: string, vars?: Record<string, unknown>) => i18next.t(key, vars);
  assert.match(limitText({ key: "hosts.max", limit: 3, used: 0 }, t), /Unused one-time codes are holding/);
  assert.equal(limitText({ key: "hosts.max", limit: 3, used: 3 }, t), "Limit reached for devices that can run AI (3)");
});

test("enrollment safety and pending-codes messages use consistent terminology across zh-CN, zh-TW, and ja", () => {
  const keys = [
    "Unused one-time codes are holding the remaining slots for devices that can run AI ({{active}} of {{limit}} active). They expire in a few minutes and free those slots — try again shortly.",
    "A device used this one-time code while you were away. Is it yours?",
    "Device: {{id}}",
    "Check the command output on your device — it is yours only if the device ID shown there matches this one.",
    "Yes, add it",
    "Not mine — get a new code",
    "The previous command was discarded and that device was not added.",
    "The previous command was discarded.",
    "{{id}} is already in your account. Remove it in My devices if it is not yours.",
    "Could not verify whether {{id}} joined your account. Check My devices before getting a new one-time code.",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": cloudDevicesZhCN, "zh-TW": cloudDevicesZhTW, ja: cloudDevicesJa })) {
    const dict = table as Record<string, string>;
    for (const key of keys) {
      const val = dict[key];
      assert.ok(val, `${lang} translates "${key}"`);
      for (const slot of key.match(/\{\{\w+\}\}/g) ?? []) assert.ok(val.includes(slot), `${lang} keeps ${slot}`);
    }
    assert.doesNotMatch(dict[keys[0]!]!, /安装码|安裝碼|セットアップコード/, `${lang} uses consistent one-time code terminology`);
  }
});
