// droppen.app's consent page answering a browser hand-off (docs/local-aggregator.md
// §4.9), clicked for real — mounted into a real DOM (jsdom) with
// an account that answers `/v1/me` and issues codes when asked:
//
// - the tab that hands the code over is opened in the click, and closed again
//   on every way out before a code is sealed (the plan's limit, a cancel);
// - a second click while the first is under way issues no second code;
// - while the device is expected to take the code, the person can stop
//   waiting (the device says a refusal in its own tab, not to this one).
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { installLiveDom, until, walk } from "./live-dom.js";

// The page is droppen.app's `/link`.
(globalThis as { location?: unknown }).location = { origin: "https://droppen.app", host: "droppen.app", pathname: "/link", hash: "", search: "", href: "https://droppen.app/link" };
const container = installLiveDom();
const flush = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));

const i18next = (await import("i18next")).default;
const { I18nextProvider, initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({ lng: "en", resources: {}, keySeparator: false, nsSeparator: false, interpolation: { escapeValue: false } });
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { createRoot } = await import("react-dom/client");
const { handoffHandshake, LinkFlow, setHandshakeForTest } = await import("../src/features/link/link-popup.js");
const { cloudKey, DroppenSection } = await import("../src/features/link/link-settings.js");
const { linkFlowFor } = await import("../src/features/link/link-flow.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { apiFor } = await import("../src/lib/machines/registry.js");
type HandoffRequest = import("../src/features/link/handoff.js").HandoffRequest;
type CloudAccount = import("../src/lib/hub/account.js").CloudAccount;
type HubLink = import("../src/lib/hub/link.js").HubLink;

const HANDOFF: HandoffRequest = {
  attempt: "0123456789abcdef0123456789abcdef",
  key: "ab".repeat(32),
  state: "cd".repeat(16),
  origin: "http://127.0.0.1:51234",
  expiresMs: Date.now() + 10 * 60_000,
  machine: { hostname: "laptop", signKey: "11".repeat(32), dhKey: "22".repeat(32), enrolled: null },
};

/** The tab `window.open` gives: what it was told, whether it was closed or sent anywhere. */
interface Tab {
  closed: boolean;
  opener: unknown;
  sentTo: string[];
  close(): void;
  document: { title: string; body: { style: { cssText: string }; textContent: string } };
  location: { replace(url: string): void };
}
let tabs: Tab[] = [];
(window as unknown as { open: () => Tab }).open = () => {
  const tab: Tab = {
    closed: false,
    opener: window,
    sentTo: [],
    close() {
      this.closed = true;
    },
    document: { title: "", body: { style: { cssText: "" }, textContent: "" } },
    location: { replace: (url) => void tab.sentTo.push(url) },
  };
  tabs.push(tab);
  return tab;
};

function plan(hosts: number, limit: number | null) {
  return {
    id: "free",
    source: "default",
    status: "active",
    periodStartMs: null,
    periodEndMs: null,
    gracePlan: null,
    graceUntilMs: null,
    entitlements: { "hosts.max": limit },
    usage: { storageBytes: 0, devices: 1, hosts, machines: hosts },
  };
}

/** An account whose `/v1/me` says `hosts` of `limit` used, and whose codes come when `issue` says. */
function account(hosts: number, limit: number | null, issue: () => Promise<unknown>) {
  const asked = { codes: 0 };
  const view = { account: "a-1", email: { address: "me@example.com", verified: true }, plan: plan(hosts, limit), chainSeq: 1, chainV3: null, machines: [], devices: [] };
  const value = {
    account: "a-1",
    api: { me: async () => view },
    session: { token: "t" },
    chain: null,
    startEnrollment: () => {
      asked.codes++;
      return issue();
    },
    completeEnrollment: () => new Promise(() => undefined),
  } as unknown as CloudAccount;
  return { value, asked };
}

const byTestId = (id: string) => walk(container).find((n) => n.getAttribute("data-testid") === id);
function click(id: string) {
  const node = byTestId(id);
  assert.ok(node, `${id} is on the page`);
  const key = Object.keys(node).find((k) => k.startsWith("__reactProps$"));
  assert.ok(key, "rendered by React");
  (node as unknown as Record<string, { onClick: () => void }>)[key].onClick();
}

async function mount(acc: CloudAccount) {
  tabs = [];
  sessionStorage.clear();
  setHandshakeForTest(handoffHandshake(HANDOFF));
  const root = createRoot(container as never);
  root.render(<LinkFlow account={acc} link={null as unknown as HubLink} />);
  await until("the consent page", () => !!byTestId("link-confirm"));
  return root;
}

test("the plan's limit, after the tab was opened in the click: the tab closes and no code is issued", async (t) => {
  const { value, asked } = account(1, 1, async () => ({}));
  const root = await mount(value);
  t.after(() => root.unmount());
  click("link-confirm");
  await until("the limit", () => !!byTestId("plan-limit"));
  assert.equal(tabs.length, 1, "the tab was opened in the click");
  assert.equal(tabs[0].closed, true, "and closed again: no tab left saying it hands a code over");
  assert.deepEqual(tabs[0].sentTo, []);
  assert.equal(asked.codes, 0);
});

test("a second click while the first is under way issues no second code and opens no second tab", async (t) => {
  const { value, asked } = account(0, 3, () => new Promise(() => undefined));
  const root = await mount(value);
  t.after(() => root.unmount());
  click("link-confirm");
  click("link-confirm");
  await until("the code being issued", () => asked.codes > 0);
  await flush();
  assert.equal(asked.codes, 1);
  assert.equal(tabs.length, 1);
  assert.equal(byTestId("link-confirm"), undefined, "no button to click again while it runs");
});

test("cancelled while the code is issued: the code goes nowhere and the tab closes", async (t) => {
  let issue: (code: unknown) => void = () => undefined;
  const { value, asked } = account(0, 3, () => new Promise((resolve) => (issue = resolve)));
  const root = await mount(value);
  t.after(() => root.unmount());
  click("link-confirm");
  await until("the code being issued", () => asked.codes === 1 && !!byTestId("link-handoff-waiting"));
  assert.match(byTestId("link-handoff-waiting")!.textContent, /If the device's tab says it did not take the code, cancel here/);
  click("link-cancel");
  await until("cancelled", () => !!byTestId("link-cancelled"));
  issue({ token: () => new Uint8Array(16) });
  await flush();
  assert.equal(tabs.length, 1);
  assert.deepEqual(tabs[0].sentTo, [], "nothing handed over after the cancel");
  assert.equal(tabs[0].closed, true);
});

test("popup finish posts rh-link/done immediately, stays open, and restores done on reload for the same nonce", async (t) => {
  sessionStorage.clear();
  const posted: { message: { t: string }; origin: string }[] = [];
  let closed = 0;
  const savedOpener = Object.getOwnPropertyDescriptor(window, "opener");
  const savedClose = window.close;
  const savedSetTimeout = globalThis.setTimeout;
  const scheduledDelays: number[] = [];
  Object.defineProperty(window, "opener", {
    configurable: true,
    value: { postMessage: (message: { t: string }, origin: string) => void posted.push({ message, origin }) },
  });
  window.close = () => {
    closed++;
  };
  const fp = new Uint8Array(16).fill(0xaa);
  const signKey = new Uint8Array(32).fill(0x11);
  const dhKey = new Uint8Array(32).fill(0x22);
  const enrolledAccount = {
    account: "a-1",
    api: { me: async () => ({ account: "a-1", email: { address: "me@example.com", verified: true }, plan: plan(0, 3), chainSeq: 1, chainV3: null, machines: [], devices: [] }) },
    session: { token: "t" },
    chain: null,
    fingerprint: async () => fp,
    machine: (id: string) => (id === "m-1" ? { signKey, dhKey } : undefined),
  } as unknown as CloudAccount;
  const nonce = "f".repeat(32);
  const handshake = {
    state: "ready" as const,
    handoff: null,
    cb: "http://127.0.0.1:51234",
    request: {
      t: "rh-link/request" as const,
      v: 1 as const,
      nonce,
      machine: {
        hostname: "laptop",
        signKey: "11".repeat(32),
        dhKey: "22".repeat(32),
        enrolled: { accountFp: "aa".repeat(16), id: "m-1" },
      },
      aggregator: null,
      aggregate: false,
    },
    opener: null,
  };
  setHandshakeForTest(handshake);
  let root = createRoot(container as never);
  t.after(() => {
    globalThis.setTimeout = savedSetTimeout;
    root.unmount();
    sessionStorage.clear();
    window.close = savedClose;
    if (savedOpener) Object.defineProperty(window, "opener", savedOpener);
    else delete (window as unknown as Record<string, unknown>).opener;
  });
  root.render(<LinkFlow account={enrolledAccount} link={null as unknown as HubLink} />);
  await until("the confirm button", () => !!byTestId("link-confirm"));
  // Spy on setTimeout only around the finish click to confirm no auto-close timer is armed.
  globalThis.setTimeout = ((fn: TimerHandler, delay?: number, ...args: unknown[]) => {
    if (typeof delay === "number" && delay >= 1000) scheduledDelays.push(delay);
    return savedSetTimeout(fn, delay, ...args);
  }) as typeof setTimeout;
  click("link-confirm");
  await until("done screen", () => !!byTestId("link-done") && !!byTestId("link-next-step"));
  globalThis.setTimeout = savedSetTimeout;
  assert.ok(posted.some((p) => p.message.t === "rh-link/done" && p.origin === "http://127.0.0.1:51234"), "posts rh-link/done to opener");
  assert.deepEqual(scheduledDelays, [], "no auto-close timeout scheduled");
  assert.equal(closed, 0, "popup stays open until user clicks open my devices or close");
  assert.ok(byTestId("link-open-devices"));
  assert.ok(byTestId("link-close"));
  // Only nonce, machine name, and already flag are persisted in sessionStorage (no keys or secrets).
  const stored = sessionStorage.getItem("rh.cloud.link-done");
  assert.deepEqual(stored ? JSON.parse(stored) : null, { nonce, machine: "m-1", already: true });

  // Simulating a reload of the popup: opener re-sends the same nonce, popup goes straight back to done.
  root.unmount();
  setHandshakeForTest(handshake);
  root = createRoot(container as never);
  root.render(<LinkFlow account={enrolledAccount} link={null as unknown as HubLink} />);
  await until("reloaded done screen", () => !!byTestId("link-done") && !!byTestId("link-next-step"));
  assert.equal(byTestId("link-confirm"), undefined, "must not ask to add the same device again after reload");

  // Reloading with a different nonce (new sign-in attempt) returns to the consent screen.
  root.unmount();
  setHandshakeForTest({ ...handshake, request: { ...handshake.request, nonce: "e".repeat(32) } });
  root = createRoot(container as never);
  root.render(<LinkFlow account={enrolledAccount} link={null as unknown as HubLink} />);
  await until("consent screen for different nonce", () => !!byTestId("link-confirm"));
  assert.equal(byTestId("link-done"), undefined, "different nonce must not restore previous done screen");

  // Reloading after switching to another account returns to the consent screen.
  const freshHandshake = {
    ...handshake,
    request: { ...handshake.request, machine: { ...handshake.request.machine, enrolled: null } },
  };
  const otherAccount = {
    ...enrolledAccount,
    account: "b-2",
    api: { me: async () => ({ account: "b-2", email: { address: "other@example.com", verified: true }, plan: plan(0, 3), chainSeq: 1, chainV3: null, machines: [], devices: [] }) },
    fingerprint: async () => new Uint8Array(16).fill(0xbb),
    machine: (id: string) => (id === "m-1" ? { signKey: new Uint8Array(32).fill(0x99), dhKey } : undefined),
  } as unknown as CloudAccount;
  root.unmount();
  setHandshakeForTest(freshHandshake);
  root = createRoot(container as never);
  root.render(<LinkFlow account={otherAccount} link={null as unknown as HubLink} />);
  await until("consent screen after switching account", () => !!byTestId("link-confirm"));
  assert.equal(byTestId("link-done"), undefined, "switched account must not restore done screen");

  // Reloading after the device was removed from the same account returns to the consent screen.
  const removedDeviceAccount = {
    ...enrolledAccount,
    machine: () => undefined,
  } as unknown as CloudAccount;
  root.unmount();
  setHandshakeForTest(freshHandshake);
  root = createRoot(container as never);
  root.render(<LinkFlow account={removedDeviceAccount} link={null as unknown as HubLink} />);
  await until("consent screen after device removal", () => !!byTestId("link-confirm"));
  assert.equal(byTestId("link-done"), undefined, "removed device must not restore done screen");

  // While account data is still loading, do not flash done and do not clear sessionStorage; restore once loaded.
  let loaded = false;
  const listeners = new Set<() => void>();
  const loadingAccount = {
    ...enrolledAccount,
    machine: (id: string) => (loaded && id === "m-1" ? { signKey, dhKey } : undefined),
    onChange: (fn: () => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
  } as unknown as CloudAccount;
  root.unmount();
  setHandshakeForTest(freshHandshake);
  root = createRoot(container as never);
  root.render(<LinkFlow account={loadingAccount} link={null as unknown as HubLink} />);
  await until("consent while account loads", () => !!byTestId("link-confirm"));
  assert.equal(byTestId("link-done"), undefined, "must not flash done before account data loads");
  assert.ok(sessionStorage.getItem("rh.cloud.link-done"), "must not erase remembered done result while account loads");
  // Drawn is not yet listening: said before the page's effects have run, the change would go unheard.
  await until("the page follows the account", () => listeners.size > 0);
  loaded = true;
  for (const fn of listeners) fn();
  await until("done once account loads", () => !!byTestId("link-done") && !!byTestId("link-next-step"));
  assert.equal(byTestId("link-confirm"), undefined);
});

test("DroppenSection resets a done link flow to idle once cloud status is linked", async (t) => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, retryOnMount: false, staleTime: Infinity, gcTime: Infinity } } });
  client.setQueryData(cloudKey(LOCAL), {
    state: "linked",
    localAuth: true,
    canManage: true,
    hub: "wss://hub.example",
    hubWeb: "https://my.example.test",
    owner: "me",
    remoteAccess: [],
    aggregator: { enabled: false },
    account: { id: "a-1", email: "me@example.com", fingerprint: "aa bb" },
    machine: { hostname: "laptop", id: "m-1", fingerprint: "cc dd" },
    link: { running: true, connected: true, sinceMs: null, error: null, refused: null, alarms: [], machines: 1, devices: 1 },
  });
  const flow = linkFlowFor(LOCAL, apiFor(LOCAL), client);
  flow.state.set({ kind: "done", email: "me@example.com", machine: "m-1" });
  const root = createRoot(container as never);
  t.after(() => {
    root.unmount();
    flow.state.set({ kind: "idle" });
    flow.opener.close();
    client.clear();
  });
  root.render(
    <I18nextProvider i18n={i18next}>
      <QueryClientProvider client={client}>
        <DroppenSection />
      </QueryClientProvider>
    </I18nextProvider>,
  );
  await until("done flow reset to idle", () => flow.state.get().kind === "idle" && byTestId("droppen-section")?.getAttribute("data-flow") === "idle");
  assert.ok(byTestId("droppen-linked"), "shows linked table immediately");
  assert.equal(byTestId("droppen-progress"), undefined, "does not spin while popup stays open");
});
