// Contract tests for web clock_skew refusal handling:
// 1. All 4 401-interception points isolate `clock_skew` (never set refusal, never registerAfresh, never clearSession, never destroy shell).
// 2. HubLink skips renew() on WS `error { code: "clock_skew" }` + 4401 and enters slow backoff (>= 15s on first retry).
// 3. Local link-settings renders both Hub clock_skew and Relay-only clock_skew (while connected === true), and degrades cleanly on <= v0.2.155 payloads.
// 4. linkErrorText and LinkReturnView map 409 `clock_skew` to calibration + re-pairing guidance.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
for (const name of ["addEventListener", "removeEventListener", "dispatchEvent"] as const) {
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value: window[name].bind(window) });
}
const meta = document.createElement("meta");
meta.name = "rh-hub";
meta.content = "wss://hub.test";
document.head.appendChild(meta);
Object.defineProperty(globalThis, "indexedDB", {
  configurable: true,
  writable: true,
  value: {
    open() {
      throw new Error("test uses MemoryKeyStore");
    },
  },
});

const originalFetch = globalThis.fetch;
let fetchHandler: typeof fetch = async () => new Response("{}", { status: 500 });
globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => fetchHandler(input, init)) as typeof fetch;

after(() => {
  globalThis.fetch = originalFetch;
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { generateDeviceKeys, loadDeviceKeys, MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { clearSession, HubApi, HubApiError, loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { deviceKey } = await import("../src/lib/hub/account-storage.js");
const { refusalOf } = await import("../src/lib/hub/account/devices.js");
const { AccountSession, openAccount } = await import("../src/lib/hub/account/session.js");
import type { FollowLink } from "../src/lib/hub/follow.js";
const { ChainFollower, REMOVED_CLOSE } = await import("../src/lib/hub/follow.js");
const { HubLink, SIGN_IN_REFUSED } = await import("../src/lib/hub/link.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");
const { cloudKey, DroppenSection } = await import("../src/features/link/link-settings.js");
const { linkErrorText } = await import("../src/features/link/opener.js");
const { LinkReturnView } = await import("../src/features/link/link-return.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { makeI18n } = await import("./render.js");

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  clearSession();
  localStorage.clear();
  await i18n.changeLanguage("en");
});

const enI18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, v),
    removeItem: (k: string) => void map.delete(k),
  };
}

test("401 isolation #1: refusalOf returns null for 401 clock_skew but still returns denied for generic 401", () => {
  assert.equal(refusalOf(new HubApiError(401, "clock_skew", "clock skew")), null);
  assert.equal(refusalOf(new HubApiError(401, "denied", "denied")), "denied");
  assert.equal(refusalOf(new HubApiError(403, "device_removed", "removed")), "removed");
  assert.equal(refusalOf(new HubApiError(410, "account_deleted", "deleted")), "deleted");
});

test("401 isolation #2: AccountSession.renewAfter401 does not setRefusal on 401 clock_skew", async () => {
  const keys = await generateDeviceKeys();
  const refusals: string[] = [];
  const api = {
    sessionChallenge: async () => new Uint8Array(32),
    deviceSession: async () => {
      throw new HubApiError(401, "clock_skew", "clock skew");
    },
  } as unknown as HubApi;
  const session = new AccountSession(
    { account: "a-1", deviceId: "d-1", emit: () => undefined },
    {
      api,
      session: { account: "a-1", token: "stale-tok", expiresMs: 0, device: "d-1" },
      keys,
      origin: "https://hub.test",
      deviceSignNote: { read: () => null, write: () => undefined },
      getRefusal: () => (refusals[0] as never) ?? null,
      setRefusalValue: (r) => void refusals.push(r),
      onKeepFresh: () => undefined,
      onStop: () => undefined,
    },
  );
  const next = await session.renewAfter401("stale-tok");
  assert.equal(next, null);
  assert.deepEqual(refusals, [], "clock_skew must never call setRefusal");
});

test("401 isolation #3: openAccount rethrows clock_skew without setting refusal or calling registerAfresh", async () => {
  const store = new MemoryKeyStore();
  await loadDeviceKeys(store);
  const storage = memoryStorage();
  storage.setItem(deviceKey("a-1"), "d-existing");

  let registerCalls = 0;
  const api = {
    renew: null,
    registerDevice: async () => {
      registerCalls++;
      return "d-new";
    },
    sessionChallenge: async () => new Uint8Array(32),
    deviceSession: async () => {
      throw new HubApiError(401, "clock_skew", "clock skew");
    },
    logout: async () => undefined,
  } as unknown as HubApi;

  const refusals: string[] = [];
  await assert.rejects(
    openAccount(
      api,
      { account: "a-1", token: "login-tok", expiresMs: Date.now() + 60_000 },
      store,
      { storage },
      (own, id, k) => {
        const account = {
          account: "a-1",
          deviceId: id,
          session: own,
          keys: k,
          keyring: { load: async () => undefined },
          renewer: async () => null,
          chain: { seq: 0 },
          standing: "absent" as const,
          pinned: false,
          refusal: null,
          lostDevice: null,
          lostWhy: null,
          renewSession: async () => {
            throw new HubApiError(401, "clock_skew", "clock skew");
          },
          sync: async () => 0,
          setRefusal: (r: string) => {
            refusals.push(r);
          },
          confirmRemoval: async () => false,
          stopSession: () => undefined,
          settle: async () => undefined,
        };
        const sessionFlow = new AccountSession(
          { account: "a-1", deviceId: id, emit: () => undefined },
          {
            api,
            session: own,
            keys: k,
            origin: "https://hub.test",
            deviceSignNote: { read: () => null, write: () => undefined },
            getRefusal: () => null,
            setRefusalValue: () => undefined,
            onKeepFresh: () => undefined,
            onStop: () => undefined,
          },
        );
        return { account: account as never, session: sessionFlow };
      },
    ),
    (err: unknown) => err instanceof HubApiError && err.code === "clock_skew",
  );
  assert.equal(registerCalls, 0, "openAccount must never call registerAfresh on clock_skew");
  assert.deepEqual(refusals, [], "openAccount must never set refusal on clock_skew");
});

test("401 isolation #4: ChainFollower.checkRemoved does not call onRefused when sync throws 401 clock_skew", async () => {
  let stateCb: ((s: "connecting" | "open" | "closed") => void) | null = null;
  const fakeLink: FollowLink = {
    state: "open",
    lastClose: null,
    onState: (fn) => {
      stateCb = fn;
      return () => undefined;
    },
    onControl: () => () => undefined,
    onChain: () => () => undefined,
    sendControl: () => true,
    attest: () => true,
  };
  const fakeAccount = {
    refusal: null,
    standing: "active",
    chain: { seq: 1 },
    forked: null,
    isAdmin: true,
    onChange: () => () => undefined,
    sync: async () => {
      throw new HubApiError(401, "clock_skew", "clock skew");
    },
    receiveMail: async () => undefined,
    attestation: async () => ({ seq: 1 }),
  };
  let removedCalls = 0;
  let refusedCalls = 0;
  const follower = new ChainFollower({
    link: fakeLink,
    account: fakeAccount as never,
    onRemoved: () => {
      removedCalls++;
    },
    onRefused: () => {
      refusedCalls++;
    },
    attestEveryMs: 60_000,
  });
  follower.start();
  try {
    fakeLink.state = "closed";
    fakeLink.lastClose = REMOVED_CLOSE;
    stateCb?.("closed");
    await follower.idle();
    assert.equal(removedCalls, 0);
    assert.equal(refusedCalls, 0, "ChainFollower must not call onRefused on 401 clock_skew");
  } finally {
    follower.stop();
  }
});

test("401 isolation #5: CloudApp enters ClockSkewScreen on 401 clock_skew without clearing session or showing RefusedScreen/AuthScreen", async () => {
  const store = new MemoryKeyStore();
  await loadDeviceKeys(store);
  const expiredSession = { account: "a-skew", token: "tok-1", expiresMs: Date.now() - 10_000, device: "d-1" };
  saveSession(expiredSession);
  localStorage.setItem(deviceKey("a-skew"), "d-1");
  window.history.replaceState(null, "", "/sessions");

  const serverTimeMs = Date.now() - 12 * 60_000;
  fetchHandler = async (input) => {
    const url = String(input);
    if (url.endsWith("/v1/session/challenge")) {
      return new Response(JSON.stringify({ nonce: "11".repeat(32) }), { status: 200, headers: { "content-type": "application/json" } });
    }
    if (url.endsWith("/v1/session")) {
      return new Response(
        JSON.stringify({ error: "clock_skew", message: "device clock is too far off", server_time_ms: serverTimeMs }),
        { status: 401, headers: { "content-type": "application/json" } },
      );
    }
    return new Response("{}", { status: 404 });
  };

  root = createRoot(container);
  await act(async () => {
    root!.render(
      <QueryClientProvider client={new QueryClient()}>
        <I18nextProvider i18n={i18n}>
          <CloudApp store={store} keyReadRetryMs={[0]}>
            <div data-testid="the-app" />
          </CloudApp>
        </I18nextProvider>
      </QueryClientProvider>,
    );
  });

  const end = Date.now() + 5_000;
  while (!container.querySelector('[data-testid="clock-skew-screen"]')) {
    if (Date.now() > end) {
      assert.fail(`expected ClockSkewScreen, got: ${container.innerHTML.slice(0, 600)}`);
    }
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
  assert.ok(loadSession(), "session must stay preserved in localStorage on clock_skew");
  assert.equal(container.querySelector('[data-testid="device-refused"]'), null, "must not show RefusedScreen");
  assert.ok(container.querySelector('[data-testid="clock-skew-retry"]'), "retry button must be shown");
});

test("HubLink skips renew() and uses slow backoff on WS error clock_skew + 4401", async (t) => {
  const keys = await generateDeviceKeys();
  let renewCalls = 0;
  let currentNow = 1_700_000_000_000;
  const serverTimeMs = currentNow - 10 * 60_000;

  class SkewSocket {
    binaryType = "blob";
    readyState = 1;
    onopen: ((ev: unknown) => void) | null = null;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;
    constructor() {
      setTimeout(() => {
        this.onmessage?.({ data: JSON.stringify({ t: "challenge", nonce: "22".repeat(32) }) });
      }, 0);
    }
    send(data: string | ArrayBufferLike | ArrayBufferView): void {
      if (typeof data !== "string") return;
      const msg = JSON.parse(data) as { t?: string };
      if (msg.t === "login") {
        setTimeout(() => {
          this.onmessage?.({ data: JSON.stringify({ t: "error", code: "clock_skew", message: "clock skew", server_time_ms: serverTimeMs }) });
          this.onclose?.({ code: SIGN_IN_REFUSED, reason: "clock skew" });
        }, 0);
      }
    }
    close(): void {}
  }

  const link = new HubLink({
    url: "wss://hub.test/v1/client",
    origin: "https://hub.test",
    account: "a-1",
    deviceId: "d-1",
    token: "tok",
    signKey: keys.sign.privateKey,
    renew: async () => {
      renewCalls++;
    },
    makeSocket: () => new SkewSocket(),
    now: () => currentNow,
    random: () => 0.5,
  });
  t.after(() => link.stop());

  const retrySeen = new Promise<number>((resolve) => {
    link.onRetry((at) => {
      if (at !== null) resolve(at);
    });
  });

  link.start();
  const retryAt = await retrySeen;
  const waitMs = retryAt - currentNow;
  assert.equal(renewCalls, 0, "must skip renew() on WS clock_skew + 4401");
  assert.ok(waitMs >= 15_000 && waitMs <= 30_000, `expected slow backoff in [15000, 30000], got ${waitMs}`);
});

test("link-settings shows Hub clock_skew, Relay-only clock_skew (while connected), and handles <= v0.2.155 payloads", () => {
  const renderWithLink = (link: Record<string, unknown>) => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false, retryOnMount: false, gcTime: Infinity } } });
    client.setQueryData(cloudKey(LOCAL), {
      state: "linked",
      localAuth: true,
      canManage: true,
      hub: "wss://hub.example",
      hubWeb: "https://hub.example",
      owner: "me",
      remoteAccess: [],
      aggregator: { enabled: false },
      account: { id: "a-1", email: "me@example.com", fingerprint: "aa bb" },
      machine: { hostname: "laptop", id: "m-1", fingerprint: "cc dd" },
      link,
    });
    const html = renderToStaticMarkup(
      <I18nextProvider i18n={enI18n}>
        <QueryClientProvider client={client}>
          <DroppenSection />
        </QueryClientProvider>
      </I18nextProvider>,
    );
    client.clear();
    return html;
  };

  // State 1: Hub clock_skew (> 5 min)
  const hubSkewHtml = renderWithLink({
    running: true,
    connected: false,
    sinceMs: null,
    error: null,
    refused: "raw hub refused message",
    refusalCode: "clock_skew",
    clockSkewMs: 420_000,
    serverTimeMs: 1_700_000_000_000,
    alarms: [],
    machines: 1,
    devices: 2,
  });
  assert.match(hubSkewHtml, /data-testid="droppen-hub-clock-skew"/);
  assert.doesNotMatch(hubSkewHtml, /raw hub refused message/, "must show friendly clock_skew wording, not raw refused string");

  // State 2: Relay-only clock_skew (60s-300s, Hub connected === true!)
  const relaySkewHtml = renderWithLink({
    running: true,
    connected: true,
    sinceMs: 1_700_000_000_000,
    error: null,
    refused: null,
    refusalCode: null,
    clockSkewMs: null,
    serverTimeMs: null,
    relayClockSkewMs: -120_000,
    relayServerTimeMs: 1_700_000_120_000,
    alarms: [],
    machines: 1,
    devices: 2,
  });
  assert.match(relaySkewHtml, /connected/, "must keep connected status row");
  assert.match(relaySkewHtml, /data-testid="droppen-relay-clock-skew"/, "must show relay-only clock skew warning even when connected === true");

  // Old device (<= v0.2.155): none of the new fields exist
  const legacyHtml = renderWithLink({
    running: true,
    connected: true,
    sinceMs: 1_700_000_000_000,
    error: null,
    refused: null,
    alarms: [],
    machines: 1,
    devices: 2,
  });
  assert.match(legacyHtml, /connected/);
  assert.doesNotMatch(legacyHtml, /droppen-hub-clock-skew/);
  assert.doesNotMatch(legacyHtml, /droppen-relay-clock-skew/);
});

test("opener linkErrorText and LinkReturnView map 409 clock_skew to calibration and new pairing code guidance", () => {
  const t = (k: string) => k;
  const openerText = linkErrorText(t, "raw clock skew error", "clock_skew");
  assert.notEqual(openerText, "raw clock skew error");
  assert.match(openerText.toLowerCase(), /clock|time/);

  const returnHtml = renderToStaticMarkup(
    <I18nextProvider i18n={enI18n}>
      <LinkReturnView state={{ kind: "error", code: "clock_skew", message: "raw clock skew error" }} />
    </I18nextProvider>,
  );
  assert.doesNotMatch(returnHtml, /raw clock skew error/);
  assert.match(returnHtml.toLowerCase(), /clock|time/);
});
