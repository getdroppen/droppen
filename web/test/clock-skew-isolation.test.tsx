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
const { AccountAlerts } = await import("../src/features/cloud/account-alerts.js");
const { accountClockSkew, noteAccountClockSkew } = await import("../src/lib/hub/clock-skew.js");
const { RelaySection } = await import("../src/features/cloud/relays.js");
const { RelayPool } = await import("../src/lib/hub/relays.js");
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
  const next = await session.renewAfter401("stale-tok").catch((err: unknown) => err);
  assert.ok(next instanceof HubApiError && next.code === "clock_skew", "renewAfter401 must rethrow clock_skew");
  assert.deepEqual(refusals, [], "clock_skew must never call setRefusal");
});

test("401 isolation #3: openAccount rethrows clock_skew (direct and via bearer 401 -> renew) without setting refusal or calling registerAfresh", async () => {
  const store = new MemoryKeyStore();
  await loadDeviceKeys(store);
  const storage = memoryStorage();
  storage.setItem(deviceKey("a-1"), "d-existing");

  let registerCalls = 0;
  let sessionCalls = 0;
  const api = new HubApi("https://hub.test", async (input, init) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    if (url.includes("/v1/devices") && method === "POST") {
      registerCalls++;
      return new Response(JSON.stringify({ id: "d-new" }), { status: 201, headers: { "content-type": "application/json" } });
    }
    if (url.includes("/v1/chain")) {
      return new Response(JSON.stringify({ error: "unauthorized", message: "session expired" }), {
        status: 401,
        headers: { "content-type": "application/json" },
      });
    }
    if (url.endsWith("/v1/session/challenge")) {
      return new Response(JSON.stringify({ nonce: "99".repeat(32) }), { status: 200, headers: { "content-type": "application/json" } });
    }
    if (url.endsWith("/v1/session")) {
      sessionCalls++;
      return new Response(JSON.stringify({ error: "clock_skew", message: "clock skew", server_time_ms: Date.now() - 600_000 }), {
        status: 401,
        headers: { "content-type": "application/json" },
      });
    }
    return new Response("{}", { status: 404 });
  });

  const refusals: string[] = [];
  // Case A: login token (session.device omitted) -> openAccount runs renewSession() directly -> 401 clock_skew
  await assert.rejects(
    openAccount(
      api,
      { account: "a-1", token: "login-tok", expiresMs: Date.now() + 60_000 },
      store,
      { storage },
      (own, id, k) => {
        const sessionFlow = new AccountSession(
          { account: "a-1", deviceId: id, emit: () => undefined },
          {
            api,
            session: own,
            keys: k,
            origin: "https://hub.test",
            deviceSignNote: { read: () => null, write: () => undefined },
            getRefusal: () => null,
            setRefusalValue: (r) => void refusals.push(r),
            onKeepFresh: () => undefined,
            onStop: () => undefined,
          },
        );
        const account = {
          account: "a-1",
          deviceId: id,
          session: own,
          keys: k,
          keyring: { load: async () => undefined },
          renewer: (stale: string) => sessionFlow.renewAfter401(stale),
          chain: { seq: 0 },
          standing: "absent" as const,
          pinned: false,
          refusal: null,
          lostDevice: null,
          lostWhy: null,
          renewSession: () => sessionFlow.renewSession(),
          sync: async () => {
            await api.chain(own.token, 0);
            return 0;
          },
          setRefusal: (r: string) => {
            refusals.push(r);
          },
          confirmRemoval: async () => false,
          stopSession: () => undefined,
          settle: async () => undefined,
        };
        return { account: account as never, session: sessionFlow };
      },
    ),
    (err: unknown) => err instanceof HubApiError && err.code === "clock_skew",
  );
  // Case B: kept device session still valid by local clock -> sync() hits GET /v1/chain 401 -> renewAfter401 -> 401 clock_skew
  await assert.rejects(
    openAccount(
      api,
      { account: "a-1", token: "kept-tok", expiresMs: Date.now() + 30 * 60_000, device: "d-existing" },
      store,
      { storage },
      (own, id, k) => {
        const sessionFlow = new AccountSession(
          { account: "a-1", deviceId: id, emit: () => undefined },
          {
            api,
            session: own,
            keys: k,
            origin: "https://hub.test",
            deviceSignNote: { read: () => null, write: () => undefined },
            getRefusal: () => null,
            setRefusalValue: (r) => void refusals.push(r),
            onKeepFresh: () => undefined,
            onStop: () => undefined,
          },
        );
        const account = {
          account: "a-1",
          deviceId: id,
          session: own,
          keys: k,
          keyring: { load: async () => undefined },
          renewer: (stale: string) => sessionFlow.renewAfter401(stale),
          chain: { seq: 0 },
          standing: "absent" as const,
          pinned: false,
          refusal: null,
          lostDevice: null,
          lostWhy: null,
          renewSession: () => sessionFlow.renewSession(),
          sync: async () => {
            await api.chain(own.token, 0);
            return 0;
          },
          setRefusal: (r: string) => {
            refusals.push(r);
          },
          confirmRemoval: async () => false,
          stopSession: () => undefined,
          settle: async () => undefined,
        };
        return { account: account as never, session: sessionFlow };
      },
    ),
    (err: unknown) => err instanceof HubApiError && err.code === "clock_skew",
  );
  assert.equal(registerCalls, 0, "openAccount must never call registerAfresh on clock_skew");
  assert.equal(sessionCalls, 2);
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

test("bearer 401 unauthorized -> renew 401 clock_skew enters ClockSkewScreen, keeps session, 0 registerDevice, and backs off repeat 401s", async () => {
  const store = new MemoryKeyStore();
  await loadDeviceKeys(store);
  // Local clock thinks the kept session is still valid (> 5 min left), while the hub expired it.
  const keptSession = { account: "a-skew-bearer", token: "expired-on-hub", expiresMs: Date.now() + 30 * 60_000, device: "d-1" };
  saveSession(keptSession);
  localStorage.setItem(deviceKey("a-skew-bearer"), "d-1");
  window.history.replaceState(null, "", "/sessions");

  const serverTimeMs = Date.now() + 10 * 60_000;
  let sessionPostCalls = 0;
  let registerDeviceCalls = 0;
  fetchHandler = async (input, init) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    if (url.includes("/v1/devices") && method === "POST") {
      registerDeviceCalls++;
      return new Response(JSON.stringify({ id: "d-unexpected" }), { status: 201, headers: { "content-type": "application/json" } });
    }
    if (url.includes("/v1/chain") || url.includes("/v1/me")) {
      return new Response(JSON.stringify({ error: "unauthorized", message: "session expired" }), {
        status: 401,
        headers: { "content-type": "application/json" },
      });
    }
    if (url.endsWith("/v1/session/challenge")) {
      return new Response(JSON.stringify({ nonce: "66".repeat(32) }), { status: 200, headers: { "content-type": "application/json" } });
    }
    if (url.endsWith("/v1/session")) {
      sessionPostCalls++;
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
      assert.fail(`expected ClockSkewScreen on bearer 401 -> clock_skew, got: ${container.innerHTML.slice(0, 600)}`);
    }
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
  assert.ok(loadSession(), "kept session must not be cleared on bearer 401 -> clock_skew");
  assert.equal(container.querySelector('[data-testid="device-refused"]'), null, "must not show RefusedScreen");
  assert.equal(registerDeviceCalls, 0, "must never call registerDevice");
  assert.equal(sessionPostCalls, 1, "must hit POST /v1/session at most once during boot");
});

test("real HubApi -> renewAfter401 propagates clock_skew, coalesces concurrent 401s, backs off repeat 401s, and isolates ChainFollower", async () => {
  const keys = await generateDeviceKeys();
  let nowMs = 1_700_000_000_000;
  let sessionPostCalls = 0;
  let challengeCalls = 0;
  let sessionMode: "clock_skew" | "ok" = "clock_skew";
  let meCalls = 0;

  const api = new HubApi("https://hub.test", async (input) => {
    const url = String(input);
    if (url.endsWith("/v1/session/challenge")) {
      challengeCalls++;
      return new Response(JSON.stringify({ nonce: "77".repeat(32) }), { status: 200, headers: { "content-type": "application/json" } });
    }
    if (url.endsWith("/v1/session")) {
      sessionPostCalls++;
      if (sessionMode === "clock_skew") {
        return new Response(
          JSON.stringify({ error: "clock_skew", message: "clock off", server_time_ms: nowMs + 600_000 }),
          { status: 401, headers: { "content-type": "application/json" } },
        );
      }
      return new Response(
        JSON.stringify({ account: "a-1", token: "fresh-tok", expires_ms: nowMs + 3_600_000, device: "d-1" }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }
    if (url.includes("/v1/me") || url.includes("/v1/chain")) {
      meCalls++;
      return new Response(JSON.stringify({ error: "unauthorized", message: "session expired" }), {
        status: 401,
        headers: { "content-type": "application/json" },
      });
    }
    return new Response("{}", { status: 404 });
  });

  const refusals: string[] = [];
  const sessionObj = { account: "a-1", token: "stale-tok", expiresMs: nowMs + 30 * 60_000, device: "d-1" };
  const session = new AccountSession(
    { account: "a-1", deviceId: "d-1", emit: () => undefined },
    {
      api,
      session: sessionObj,
      keys,
      origin: "https://hub.test",
      deviceSignNote: { read: () => null, write: () => undefined },
      getRefusal: () => (refusals[0] as never) ?? null,
      setRefusalValue: (r) => void refusals.push(r),
      onKeepFresh: () => undefined,
      onStop: () => undefined,
      now: () => nowMs,
      random: () => 0,
    } as never,
  );
  api.renew = (stale) => session.renewAfter401(stale);

  // Two concurrent 401 calls + 3 sequential 401 calls inside the 15s slow-backoff window:
  // all 5 must throw clock_skew (not unauthorized), with only ONE POST /v1/session total!
  const [e1, e2] = await Promise.all([
    api.me(sessionObj.token).catch((e: unknown) => e),
    api.me(sessionObj.token).catch((e: unknown) => e),
  ]);
  assert.ok(e1 instanceof HubApiError && e1.code === "clock_skew", `concurrent #1 must get clock_skew, got ${String(e1)}`);
  assert.ok(e2 instanceof HubApiError && e2.code === "clock_skew", `concurrent #2 must get clock_skew, got ${String(e2)}`);
  for (let i = 0; i < 3; i++) {
    await assert.rejects(api.me(sessionObj.token), (err: unknown) => err instanceof HubApiError && err.code === "clock_skew");
  }
  assert.equal(sessionPostCalls, 1, "repeat 401s inside slow-backoff window must not re-hit POST /v1/session");
  assert.equal(challengeCalls, 1, "repeat 401s inside slow-backoff window must not re-hit challenge");
  assert.deepEqual(refusals, []);
  assert.ok(meCalls >= 5);

  // Real ChainFollower path: sync() calls api.chain() which hits 401 -> renewAfter401 -> clock_skew -> must NOT call onRefused!
  let stateCb: ((s: "connecting" | "open" | "closed") => void) | null = null;
  let refusedCalls = 0;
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
  const follower = new ChainFollower({
    link: fakeLink,
    account: {
      refusal: null,
      standing: "active",
      chain: { seq: 1 },
      forked: null,
      isAdmin: true,
      onChange: () => () => undefined,
      sync: async () => {
        await api.chain(sessionObj.token, 0);
        return 0;
      },
      receiveMail: async () => undefined,
      attestation: async () => ({ seq: 1 }),
    } as never,
    onRemoved: () => undefined,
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
    assert.equal(refusedCalls, 0, "ChainFollower must stay alive on real 401 -> renew clock_skew");
    assert.equal(sessionPostCalls, 1, "ChainFollower sync inside backoff window still hits 0 extra POST /v1/session");
  } finally {
    follower.stop();
  }

  // Advance clock past the 15s backoff window -> retries POST /v1/session; once it succeeds, backoff resets!
  nowMs += 16_000;
  sessionMode = "ok";
  const renewed = await session.renewAfter401(sessionObj.token);
  assert.equal(renewed, "fresh-tok");
  assert.equal(sessionPostCalls, 2, "after backoff window expires, renewAfter401 retries once");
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

  // State 2 gate: Relay-only clock_skew must NOT show when connected === false
  const disconnectedRelaySkewHtml = renderWithLink({
    running: true,
    connected: false,
    sinceMs: null,
    error: "offline",
    refused: null,
    relayClockSkewMs: -120_000,
    relayServerTimeMs: 1_700_000_120_000,
    alarms: [],
    machines: 1,
    devices: 2,
  });
  assert.doesNotMatch(disconnectedRelaySkewHtml, /data-testid="droppen-relay-clock-skew"/, "relay-only skew requires connected === true");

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

test("open shell /devices on 401 unauthorized -> POST /v1/session 401 clock_skew: 0 unhandled rejections, renders clock-skew banner + retry, and clears on recovery", async () => {
  const keys = await generateDeviceKeys();
  const keptSession = { account: "a-shell-skew", token: "tok-stale", expiresMs: Date.now() + 30 * 60_000, device: "d-1" };
  saveSession(keptSession);
  localStorage.setItem(deviceKey("a-shell-skew"), "d-1");

  let skewActive = true;
  let sessionPostCalls = 0;
  let registerDeviceCalls = 0;
  let auth401Count = 0;
  const serverTimeMs = Date.now() - 10 * 60_000;

  fetchHandler = async (input, init) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    if (url.includes("/v1/devices") && method === "POST") {
      registerDeviceCalls++;
      return new Response(JSON.stringify({ id: "d-unexpected" }), { status: 201, headers: { "content-type": "application/json" } });
    }
    if (url.endsWith("/v1/session/challenge")) {
      return new Response(JSON.stringify({ nonce: "77".repeat(32) }), { status: 200, headers: { "content-type": "application/json" } });
    }
    if (url.endsWith("/v1/session")) {
      sessionPostCalls++;
      if (skewActive) {
        return new Response(
          JSON.stringify({ error: "clock_skew", message: "clock skew too large", server_time_ms: serverTimeMs }),
          { status: 401, headers: { "content-type": "application/json" } },
        );
      }
      return new Response(
        JSON.stringify({ account: "a-shell-skew", token: "tok-fresh", expires_ms: Date.now() + 3_600_000, device: "d-1" }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }
    if (url.includes("/v1/relays")) {
      if (skewActive || !String((init?.headers as Record<string, string> | undefined)?.authorization ?? "").includes("tok-fresh")) {
        auth401Count++;
        return new Response(JSON.stringify({ error: "unauthorized", message: "expired" }), {
          status: 401,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response(JSON.stringify({ relays: [], account_set: [], limit: 2, emergency: [], throttled: false, agents: {} }), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }
    if (url.includes("/v1/me")) {
      if (skewActive || !String((init?.headers as Record<string, string> | undefined)?.authorization ?? "").includes("tok-fresh")) {
        auth401Count++;
        return new Response(JSON.stringify({ error: "unauthorized", message: "expired" }), {
          status: 401,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response(
        JSON.stringify({
          account: "a-shell-skew",
          email: { address: "user@example.test", verified: true, verification: "none", due_ms: null },
          devices: [],
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }
    return new Response("{}", { status: 200, headers: { "content-type": "application/json" } });
  };

  const api = new HubApi("https://hub.test");
  const refusals: string[] = [];
  const acctSession = new AccountSession(
    { account: "a-shell-skew", deviceId: "d-1", emit: () => undefined },
    {
      api,
      session: { ...keptSession },
      keys,
      origin: "https://hub.test",
      deviceSignNote: { read: () => null, write: () => undefined },
      getRefusal: () => (refusals[0] as never) ?? null,
      setRefusalValue: (r) => void refusals.push(r),
      onKeepFresh: () => undefined,
      onStop: () => undefined,
      random: () => 0,
    },
  );
  api.renew = (stale) => acctSession.renewAfter401(stale);

  const fakeAccount = {
    account: "a-shell-skew",
    deviceId: "d-1",
    api,
    session: (acctSession as unknown as { deps: { session: typeof keptSession } }).deps.session,
    keys,
    refusal: null,
    standing: "active" as const,
    chain: {
      isV3: true,
      seq: 1,
      pendingPasskeyJoins: () => [],
      pendingRecoveries: () => [],
      activeDevices: () => [],
      deviceRecord: () => undefined,
      entryAt: () => undefined,
    },
    isAdmin: true,
    rotationDue: false,
    missingUserKey: null,
    missingHostKeys: [] as string[],
    alerts: () => [],
    pendingRecoveries: () => [],
    pendingPasskeys: () => [],
    heldChanges: () => [],
    version: 0,
    onChange: () => () => undefined,
    renewSession: () => acctSession.renewSession(),
  };

  let wakeCalls = 0;
  const fakeLink = {
    state: "open" as const,
    clockSkew: null,
    onState: () => () => undefined,
    onClockSkew: () => () => undefined,
    onControl: () => () => undefined,
    onPresence: () => () => undefined,
    onChain: () => () => undefined,
    wake: () => {
      wakeCalls++;
    },
  };

  const pool = new RelayPool({
    api,
    account: fakeAccount as never,
    storage: memoryStorage(),
  });

  const unhandled: unknown[] = [];
  const onUnhandled = (reason: unknown) => {
    unhandled.push(reason);
  };
  process.on("unhandledRejection", onUnhandled);

  root = createRoot(container);
  try {
    pool.start();
    const renderDevices = async (key: number) => {
      await act(async () => {
        root!.render(
          <QueryClientProvider client={new QueryClient()}>
            <I18nextProvider i18n={i18n}>
              <AccountAlerts account={fakeAccount as never} link={fakeLink as never} where="devices" onRemovePasskey={() => undefined} />
              <RelaySection key={key} pool={pool} machine={null} />
            </I18nextProvider>
          </QueryClientProvider>,
        );
      });
    };

    // Simulate navigating to /devices 4 times while HTTP 401 -> session 401 clock_skew is active.
    for (let i = 1; i <= 4; i++) {
      await renderDevices(i);
      await act(async () => {
        await new Promise((r) => setTimeout(r, 25));
      });
    }

    assert.equal(unhandled.length, 0, `expected 0 unhandled rejections on /devices, got ${unhandled.length}: ${String(unhandled[0])}`);
    assert.ok(auth401Count >= 2, `expected multiple 401 responses, got ${auth401Count}`);
    assert.equal(sessionPostCalls, 1, "POST /v1/session must stay capped at 1 inside backoff window");
    assert.equal(registerDeviceCalls, 0, "registerDevice must never be called");
    assert.deepEqual(refusals, [], "must not set refusal on clock_skew");
    assert.ok(loadSession(), "kept session in localStorage must remain intact");

    const banner = container.querySelector('[data-testid="clock-skew-banner"]');
    assert.ok(banner, "open shell /devices must render clock-skew banner");
    assert.match(banner.textContent ?? "", /about 10 minutes ahead/i);
    const retryBtn = container.querySelector<HTMLButtonElement>('[data-testid="clock-skew-banner-retry"]');
    assert.ok(retryBtn, "clock-skew banner must expose a retry button");

    // Hub recovers -> click retry -> banner clears cleanly with 0 unhandled rejections.
    skewActive = false;
    await act(async () => {
      retryBtn.click();
      await new Promise((r) => setTimeout(r, 40));
    });

    assert.equal(unhandled.length, 0, `expected 0 unhandled rejections after recovery, got ${unhandled.length}`);
    assert.equal(container.querySelector('[data-testid="clock-skew-banner"]'), null, "clock-skew banner must clear after successful retry");
    assert.ok(wakeCalls >= 1, "retry button must wake HubLink");
    assert.equal(sessionPostCalls, 2, "manual retry must attempt POST /v1/session once");
  } finally {
    pool.stop();
    acctSession.stopSession();
    process.off("unhandledRejection", onUnhandled);
  }
});

test("openAccount clears stale accountClockSkew when retry sync succeeds without session renewal (no lingering ClockSkewBanner)", async () => {
  const store = new MemoryKeyStore();
  await loadDeviceKeys(store);
  const storage = memoryStorage();
  storage.setItem(deviceKey("a-skew-no-renew"), "d-1");
  const serverTimeMs = Date.now() - 10 * 60_000;
  let clockFixed = false;
  let sessionPostCalls = 0;

  fetchHandler = async (input) => {
    const url = String(input);
    if (url.endsWith("/v1/session/challenge")) {
      return new Response(JSON.stringify({ nonce: "88".repeat(32) }), { status: 200, headers: { "content-type": "application/json" } });
    }
    if (url.endsWith("/v1/session")) {
      sessionPostCalls++;
      return new Response(
        JSON.stringify({ error: "clock_skew", message: "clock skew too large", server_time_ms: serverTimeMs }),
        { status: 401, headers: { "content-type": "application/json" } },
      );
    }
    if (url.includes("/v1/chain")) {
      if (!clockFixed) {
        return new Response(JSON.stringify({ error: "unauthorized", message: "expired" }), {
          status: 401,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response(JSON.stringify({ entries: [] }), { status: 200, headers: { "content-type": "application/json" } });
    }
    if (url.includes("/v1/me")) {
      return new Response(
        JSON.stringify({
          account: "a-skew-no-renew",
          email: { address: "user@example.test", verified: true, verification: "none", due_ms: null },
          devices: [],
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }
    return new Response("{}", { status: 200, headers: { "content-type": "application/json" } });
  };

  const api = new HubApi("https://hub.test");
  const makeOpenable = (own: { account: string; token: string; expiresMs: number; device?: string }, id: string, keys: Awaited<ReturnType<typeof generateDeviceKeys>>) => {
    const refusals: string[] = [];
    const sess = new AccountSession(
      { account: own.account, deviceId: id, emit: () => undefined },
      {
        api,
        session: own,
        keys,
        origin: "https://hub.test",
        deviceSignNote: { read: () => null, write: () => undefined },
        getRefusal: () => (refusals[0] as never) ?? null,
        setRefusalValue: (r) => void refusals.push(r),
        onKeepFresh: () => undefined,
        onStop: () => undefined,
      },
    );
    const acct = {
      account: own.account,
      deviceId: id,
      api,
      session: own,
      keys,
      keyring: { load: async () => undefined } as never,
      renewer: (stale: string) => sess.renewAfter401(stale),
      chain: {
        isV3: true,
        seq: 1,
        device: () => undefined,
        pendingPasskeyJoins: () => [],
        pendingRecoveries: () => [],
        activeDevices: () => [],
        deviceRecord: () => undefined,
        entryAt: () => undefined,
      } as never,
      standing: "active" as const,
      pinned: false,
      refusal: null,
      lostDevice: null,
      lostWhy: null,
      isAdmin: true,
      rotationDue: false,
      missingUserKey: null,
      missingHostKeys: [] as string[],
      alerts: () => [],
      pendingRecoveries: () => [],
      pendingPasskeys: () => [],
      heldChanges: () => [],
      version: 0,
      onChange: () => () => undefined,
      renewSession: () => sess.renewSession(),
      sync: async () => {
        await api.chain(own.token, 0);
        return 0;
      },
      setRefusal: (r: string) => sess.setRefusal(r as never),
      confirmRemoval: async () => false,
      stopSession: () => sess.stopSession(),
      settle: async () => undefined,
    };
    return { account: acct, session: sess };
  };

  noteAccountClockSkew("a-other-acct", { serverTimeMs, offsetMs: 600_000 });
  try {
    // Attempt 1 (clock fast): session appears expiring -> renewSession hits 401 clock_skew and records accountClockSkew.
    const fastClockSession = { account: "a-skew-no-renew", token: "tok-valid", expiresMs: Date.now() - 1_000, device: "d-1" };
    await assert.rejects(
      openAccount(api, fastClockSession, store, { storage }, (own, id, keys) => makeOpenable(own, id, keys)),
      (err: unknown) => err instanceof HubApiError && err.code === "clock_skew",
    );
    assert.equal(sessionPostCalls, 1);
    assert.ok(accountClockSkew("a-skew-no-renew"), "initial clock_skew must record accountClockSkew");

    // Attempt 2 (user synced clock and clicked Retry): kept session is no longer expiring, GET /v1/chain succeeds 200 without renewal.
    clockFixed = true;
    const validSession = { account: "a-skew-no-renew", token: "tok-valid", expiresMs: Date.now() + 30 * 60_000, device: "d-1" };
    const opened = await openAccount(api, validSession, store, { storage }, (own, id, keys) => makeOpenable(own, id, keys));
    assert.equal(sessionPostCalls, 1, "retry must succeed via direct sync() without calling POST /v1/session");
    assert.equal(accountClockSkew("a-skew-no-renew"), null, "openAccount must clear stale accountClockSkew once sync() succeeds");
    assert.ok(accountClockSkew("a-other-acct"), "clearing this account must not affect other accounts");

    const fakeLink = {
      state: "open" as const,
      clockSkew: null,
      onState: () => () => undefined,
      onClockSkew: () => () => undefined,
      onControl: () => () => undefined,
      onPresence: () => () => undefined,
      onChain: () => () => undefined,
      wake: () => undefined,
    };
    const html = renderToStaticMarkup(
      <QueryClientProvider client={new QueryClient()}>
        <I18nextProvider i18n={i18n}>
          <AccountAlerts account={opened as never} link={fakeLink as never} where="devices" onRemovePasskey={() => undefined} />
        </I18nextProvider>
      </QueryClientProvider>,
    );
    assert.doesNotMatch(html, /data-testid="clock-skew-banner"/, "ClockSkewBanner must not linger after recovery");
  } finally {
    noteAccountClockSkew("a-skew-no-renew", null);
    noteAccountClockSkew("a-other-acct", null);
  }
});
