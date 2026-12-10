// Comprehensive unit tests for clock-skew slow backoff, three wake paths,
// RelayLink error tracking, ClockSkewScreen, cloud-bar clockSkew state, and
// 4-language i18n rendering (en, zh-CN, zh-TW, ja).
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { generateDeviceKeys } = await import("../src/lib/e2e/index.js");
const { HubApi, HubApiError, hubErrorKind } = await import("../src/lib/hub/api.js");
const { AccountSession } = await import("../src/lib/hub/account/session.js");
const {
  CLOCK_SKEW_BACKOFF_CAPS_MS,
  ClockJumpDetector,
  ClockSkewBackoff,
  isClockSkewError,
  parseWsClockSkew,
} = await import("../src/lib/hub/clock-skew.js");
const { HubLink, SIGN_IN_REFUSED } = await import("../src/lib/hub/link.js");
const { RelayLink } = await import("../src/lib/hub/relay-link.js");
const { ClockSkewScreen } = await import("../src/features/cloud/clock-skew-screen.js");
const { barState, ConnectionLabel } = await import("../src/features/cloud/cloud-bar.js");
const { cloudKey, DroppenSection } = await import("../src/features/link/link-settings.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { until } = await import("./stream-fixtures.js");

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  await i18n.changeLanguage("en");
});

test("ClockSkewBackoff steps 30s -> 60s -> 120s -> 300s with equal jitter and resets cleanly", () => {
  assert.deepEqual([...CLOCK_SKEW_BACKOFF_CAPS_MS], [30_000, 60_000, 120_000, 300_000]);
  const lo = new ClockSkewBackoff();
  assert.deepEqual(
    [lo.nextDelayMs(() => 0), lo.nextDelayMs(() => 0), lo.nextDelayMs(() => 0), lo.nextDelayMs(() => 0), lo.nextDelayMs(() => 0)],
    [15_000, 30_000, 60_000, 150_000, 150_000],
  );
  const hi = new ClockSkewBackoff();
  assert.deepEqual(
    [hi.nextDelayMs(() => 1), hi.nextDelayMs(() => 1), hi.nextDelayMs(() => 1), hi.nextDelayMs(() => 1), hi.nextDelayMs(() => 1)],
    [30_000, 60_000, 120_000, 300_000, 300_000],
  );
  hi.reset();
  assert.equal(hi.nextDelayMs(() => 0.5), 22_500);
});

test("ClockJumpDetector fires when |delta(wall - mono)| > 15s (forward or backward) and reanchors", () => {
  let wall = 1_700_000_000_000;
  let mono = 1_000;
  const detector = new ClockJumpDetector({ now: () => wall, mono: () => mono });
  // Normal elapsed time: both advance together
  wall += 10_000;
  mono += 10_000;
  assert.equal(detector.check(), false);
  // 15s drift is at threshold (not > 15s)
  wall += 15_000;
  assert.equal(detector.check(), false);
  // 1ms more crosses > 15s -> triggers and reanchors
  wall += 1;
  assert.equal(detector.check(), true);
  assert.equal(detector.check(), false, "reanchored after jump");
  // Backward correction jump of -20s also triggers
  wall -= 20_000;
  assert.equal(detector.check(), true);
  assert.equal(detector.check(), false);
});

test("HubApi parses 401 clock_skew server_time_ms and degrades cleanly when omitted", async () => {
  const serverTimeMs = 1_700_000_500_000;
  const withTime = new HubApi("https://hub.test", async () =>
    new Response(JSON.stringify({ error: "clock_skew", message: "clock off", server_time_ms: serverTimeMs }), {
      status: 401,
      headers: { "content-type": "application/json" },
    }),
  );
  let err1: unknown;
  try {
    await withTime.deviceSession({ account: "a-1", device: "d-1", timeMs: 1, nonce: new Uint8Array(32), signature: new Uint8Array(64) });
  } catch (e) {
    err1 = e;
  }
  assert.ok(err1 instanceof HubApiError);
  assert.equal(err1.status, 401);
  assert.equal(err1.code, "clock_skew");
  assert.equal(err1.serverTimeMs, serverTimeMs);
  assert.equal(hubErrorKind(err1), "clockSkew");
  assert.equal(isClockSkewError(err1), true);

  // Older hub without server_time_ms
  const legacy = new HubApi("https://hub.test", async () =>
    new Response(JSON.stringify({ error: "clock_skew", message: "clock off" }), {
      status: 401,
      headers: { "content-type": "application/json" },
    }),
  );
  let err2: unknown;
  try {
    await legacy.deviceSession({ account: "a-1", device: "d-1", timeMs: 1, nonce: new Uint8Array(32), signature: new Uint8Array(64) });
  } catch (e) {
    err2 = e;
  }
  assert.ok(err2 instanceof HubApiError);
  assert.equal(err2.serverTimeMs, undefined);
  assert.equal(isClockSkewError(err2), true);
  assert.equal(isClockSkewError(new HubApiError(401, "denied", "denied")), false);
});

test("HubLink clock_skew wake paths (manual wake, clock jump > 15s) and recovery clearing", async (t) => {
  const keys = await generateDeviceKeys();
  let wall = 1_700_000_600_000;
  let mono = 1_000;
  let mode: "clock_skew" | "welcome" | "denied" = "clock_skew";
  let connects = 0;
  let renewCalls = 0;
  const serverTimeMs = 1_700_000_000_000;

  class MockSocket {
    binaryType = "blob";
    readyState = 1;
    onopen: ((ev: unknown) => void) | null = null;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;
    constructor() {
      connects++;
      setTimeout(() => {
        this.onmessage?.({ data: JSON.stringify({ t: "challenge", nonce: "33".repeat(32) }) });
      }, 0);
    }
    send(data: string | ArrayBufferLike | ArrayBufferView): void {
      if (typeof data !== "string") return;
      const msg = JSON.parse(data) as { t?: string };
      if (msg.t !== "login") return;
      setTimeout(() => {
        if (mode === "clock_skew") {
          this.onmessage?.({ data: JSON.stringify({ t: "error", code: "clock_skew", message: "clock skew", server_time_ms: serverTimeMs }) });
          this.onclose?.({ code: SIGN_IN_REFUSED, reason: "clock skew" });
        } else if (mode === "denied") {
          this.onmessage?.({ data: JSON.stringify({ t: "error", code: "denied", message: "denied" }) });
          this.onclose?.({ code: SIGN_IN_REFUSED, reason: "denied" });
        } else {
          this.onmessage?.({ data: JSON.stringify({ t: "welcome" }) });
        }
      }, 0);
    }
    close(): void {}
  }

  const skewEvents: Array<{ serverTimeMs: number | null; offsetMs: number | null } | null> = [];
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
    makeSocket: () => new MockSocket(),
    now: () => wall,
    mono: () => mono,
    random: () => 0,
    clockJumpCheckMs: 15,
    clockJumpThresholdMs: 15_000,
    heartbeatMs: 60_000,
    silenceMs: 120_000,
  });
  t.after(() => link.stop());
  link.onClockSkew((s) => skewEvents.push(s));

  // Attempt 1: clock_skew -> skips renew(), sets clockSkew, slow backoff = 15s
  link.start();
  await until(() => link.state === "closed" && link.retryAt !== null);
  assert.equal(connects, 1);
  assert.equal(renewCalls, 0);
  assert.deepEqual(link.clockSkew, { serverTimeMs, offsetMs: 600_000 });
  assert.equal(link.retryAt! - wall, 15_000);

  // Wake path #1: manual wake() reconnects immediately and resets slow backoff to 15s again
  link.wake();
  await until(() => connects === 2 && link.state === "closed" && link.retryAt !== null);
  assert.equal(renewCalls, 0);
  assert.equal(link.retryAt! - wall, 15_000, "wake() reset slow backoff step");

  // Wake path #3: local wall-clock jump > 15s interrupts slow backoff and connects immediately -> welcome clears clockSkew
  mode = "welcome";
  wall -= 600_000;
  await until(() => link.state === "open", 2_000);
  assert.equal(connects, 3);
  assert.equal(link.clockSkew, null, "welcome clears clockSkew");
  assert.equal(skewEvents.at(-1), null);
  assert.equal(renewCalls, 0);
});

test("HubLink still calls renew() on normal 4401 without clock_skew", async (t) => {
  const keys = await generateDeviceKeys();
  let renewCalls = 0;
  class DeniedSocket {
    binaryType = "blob";
    readyState = 1;
    onopen: ((ev: unknown) => void) | null = null;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;
    constructor() {
      setTimeout(() => {
        this.onmessage?.({ data: JSON.stringify({ t: "challenge", nonce: "44".repeat(32) }) });
      }, 0);
    }
    send(data: string | ArrayBufferLike | ArrayBufferView): void {
      if (typeof data !== "string") return;
      if ((JSON.parse(data) as { t?: string }).t === "login") {
        setTimeout(() => {
          this.onmessage?.({ data: JSON.stringify({ t: "error", code: "denied", message: "sign-in refused" }) });
          this.onclose?.({ code: SIGN_IN_REFUSED, reason: "denied" });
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
    makeSocket: () => new DeniedSocket(),
    now: () => 1_700_000_000_000,
    random: () => 1,
  });
  t.after(() => link.stop());
  link.start();
  await until(() => renewCalls === 1, 2_000);
  assert.equal(link.clockSkew, null);
});

test("RelayLink records clock_skew code and server_time_ms on error frame and clears on welcome", async () => {
  const keys = await generateDeviceKeys();
  const now = 1_700_000_120_000;
  const serverTimeMs = 1_700_000_000_000;
  let shouldWelcome = false;

  class MockRelaySocket {
    binaryType = "blob";
    readyState = 1;
    onopen: ((ev: unknown) => void) | null = null;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;
    constructor() {
      setTimeout(() => {
        this.onmessage?.({ data: JSON.stringify({ t: "challenge", nonce: "55".repeat(32), relay: "r-1", origin: "wss://r1.test" }) });
      }, 0);
    }
    send(data: string | ArrayBufferLike | ArrayBufferView): void {
      if (typeof data !== "string") return;
      if ((JSON.parse(data) as { t?: string }).t === "login") {
        setTimeout(() => {
          if (!shouldWelcome) {
            this.onmessage?.({ data: JSON.stringify({ t: "error", code: "clock_skew", message: "relay clock skew", server_time_ms: serverTimeMs }) });
            this.onclose?.({ code: 4401, reason: "" });
          } else {
            this.onmessage?.({ data: JSON.stringify({ t: "welcome" }) });
          }
        }, 0);
      }
    }
    close(): void {}
  }

  const relay = new RelayLink({
    relay: "r-1",
    origin: "wss://r1.test",
    account: "a-1",
    deviceId: "d-1",
    signKey: keys.sign.privateKey,
    ticket: async () => "tkt",
    makeSocket: () => new MockRelaySocket(),
    now: () => now,
  });

  await assert.rejects(relay.open(2_000), /relay clock skew/);
  assert.equal(relay.lastErrorCode, "clock_skew");
  assert.deepEqual(relay.clockSkew, { serverTimeMs, offsetMs: 120_000 });
  assert.equal(parseWsClockSkew({ t: "error", code: "denied" }), null);

  shouldWelcome = true;
  await relay.open(2_000);
  assert.equal(relay.clockSkew, null);
  assert.equal(relay.lastErrorCode, null);
  relay.close();
});

test("ClockSkewScreen supports manual retry, onPageResume wake, and clock-jump wake", async () => {
  let retries = 0;
  let resumeFn: (() => void) | null = null;
  let wall = 1_700_000_600_000;
  let mono = 1_000;

  // 1. Manual click
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <ClockSkewScreen
          serverTimeMs={1_700_000_000_000}
          detectedAtMs={wall}
          onRetry={() => {
            retries++;
          }}
          now={() => wall}
          mono={() => mono}
          resume={(fn) => {
            resumeFn = fn;
            return () => {
              resumeFn = null;
            };
          }}
          jumpCheckMs={20}
        />
      </I18nextProvider>,
    );
  });
  assert.match(container.textContent ?? "", /10 minutes ahead/);
  const btn = container.querySelector<HTMLButtonElement>('[data-testid="clock-skew-retry"]');
  assert.ok(btn);
  await act(async () => {
    btn.click();
  });
  assert.equal(retries, 1);

  // 2. Remount and trigger via onPageResume
  await act(async () => root!.unmount());
  retries = 0;
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <ClockSkewScreen
          serverTimeMs={1_700_000_900_000}
          detectedAtMs={wall}
          onRetry={() => {
            retries++;
          }}
          now={() => wall}
          mono={() => mono}
          resume={(fn) => {
            resumeFn = fn;
            return () => {
              resumeFn = null;
            };
          }}
          jumpCheckMs={20}
        />
      </I18nextProvider>,
    );
  });
  assert.match(container.textContent ?? "", /5 minutes behind/);
  assert.ok(resumeFn);
  await act(async () => {
    resumeFn!();
  });
  assert.equal(retries, 1, "onPageResume triggers retry");

  // 3. Remount and trigger via wall-clock jump > 15s
  await act(async () => root!.unmount());
  retries = 0;
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <ClockSkewScreen
          serverTimeMs={null}
          onRetry={() => {
            retries++;
          }}
          now={() => wall}
          mono={() => mono}
          resume={() => () => undefined}
          jumpCheckMs={15}
        />
      </I18nextProvider>,
    );
  });
  wall -= 120_000;
  await until(() => retries === 1, 2_000);
  assert.equal(retries, 1, "clock jump triggers retry");
});

test("cloud-bar clockSkew state maps short labels in 4 languages and RetryCountdown invokes link.wake()", async () => {
  const copy = { loaded: true, hasCopy: true, freshestMs: Date.UTC(2026, 9, 15, 9, 30) };
  const st = barState({
    link: "closed",
    presence: "online",
    channel: "error",
    mode: "offline",
    copy,
    linkRetryAt: 42_000,
    clockSkew: true,
  });
  assert.deepEqual([st.label, st.retryAt, st.notice], ["clockSkew", 42_000, true]);

  const expected: Record<string, string> = {
    en: "clock off",
    "zh-CN": "时间偏差",
    "zh-TW": "時間偏差",
    ja: "時刻ずれ",
  };
  for (const [lang, text] of Object.entries(expected)) {
    await i18n.changeLanguage(lang);
    const html = renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <ConnectionLabel label="clockSkew" retryAt={Date.now() + 42_000} />
      </I18nextProvider>,
    );
    assert.match(html, new RegExp(text));
    assert.match(html, /data-signal="warn"/);
    assert.match(html, /data-connection="clockSkew"/);
  }

  // Clicking retry countdown calls link.wake()
  await i18n.changeLanguage("en");
  let wakes = 0;
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <ConnectionLabel
          label="clockSkew"
          retryAt={Date.now() + 42_000}
          link={{
            wake: () => {
              wakes++;
            },
          }}
        />
      </I18nextProvider>,
    );
  });
  const btn = container.querySelector<HTMLButtonElement>('[data-testid="retry-now"]');
  assert.ok(btn);
  await act(async () => {
    btn.click();
  });
  assert.equal(wakes, 1);
});

test("link-settings dual clock-skew notices render in all 4 languages without fallback leaks", async () => {
  const render = (link: Record<string, unknown>) => {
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
      <I18nextProvider i18n={i18n}>
        <QueryClientProvider client={client}>
          <DroppenSection />
        </QueryClientProvider>
      </I18nextProvider>,
    );
    client.clear();
    return html;
  };

  for (const [lang, hubToken, relayToken] of [
    ["en", "ahead of Droppen", "relays allow up to 1 minute"],
    ["zh-CN", "这台设备的系统时间大约比 Droppen 服务器快", "中继仅允许 ±1 分钟偏差"],
    ["zh-TW", "這台裝置的系統時間大約比 Droppen 伺服器快", "中繼僅允許 ±1 分鐘偏差"],
    ["ja", "このデバイスのシステム時刻が Droppen サーバーより約", "中継の許容範囲は ±1 分"],
  ] as const) {
    await i18n.changeLanguage(lang);
    const hubHtml = render({
      running: true,
      connected: false,
      sinceMs: null,
      error: null,
      refused: "raw",
      refusalCode: "clock_skew",
      clockSkewMs: 420_000,
      serverTimeMs: 1_700_000_000_000,
      alarms: [],
    });
    assert.ok(hubHtml.includes(hubToken), `${lang} hub skew notice`);
    const relayHtml = render({
      running: true,
      connected: true,
      sinceMs: 1_700_000_000_000,
      error: null,
      refused: null,
      relayClockSkewMs: 120_000,
      relayServerTimeMs: 1_700_000_000_000,
      alarms: [],
    });
    assert.ok(relayHtml.includes(relayToken), `${lang} relay-only skew notice`);
  }
});

test("HubLink clears clockSkew on normal 4401 and 1006, resets backoff on jump, and stops watcher on stop()", async (t) => {
  const keys = await generateDeviceKeys();
  let wall = 1_700_000_600_000;
  const mono = 1_000;
  let mode: "clock_skew" | "denied" | "drop1006" = "clock_skew";
  let connects = 0;
  let renewCalls = 0;

  class SequenceSocket {
    binaryType = "blob";
    readyState = 1;
    onopen: ((ev: unknown) => void) | null = null;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;
    constructor() {
      connects++;
      setTimeout(() => {
        if (mode === "drop1006") {
          this.onclose?.({ code: 1006, reason: "" });
          return;
        }
        this.onmessage?.({ data: JSON.stringify({ t: "challenge", nonce: "88".repeat(32) }) });
      }, 0);
    }
    send(data: string | ArrayBufferLike | ArrayBufferView): void {
      if (typeof data !== "string") return;
      if ((JSON.parse(data) as { t?: string }).t !== "login") return;
      setTimeout(() => {
        if (mode === "clock_skew") {
          this.onmessage?.({ data: JSON.stringify({ t: "error", code: "clock_skew", message: "clock skew", server_time_ms: wall - 600_000 }) });
          this.onclose?.({ code: SIGN_IN_REFUSED, reason: "clock skew" });
        } else {
          this.onmessage?.({ data: JSON.stringify({ t: "error", code: "denied", message: "denied" }) });
          this.onclose?.({ code: SIGN_IN_REFUSED, reason: "denied" });
        }
      }, 0);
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
    makeSocket: () => new SequenceSocket(),
    now: () => wall,
    mono: () => mono,
    random: () => 1,
    clockJumpCheckMs: 15,
    clockJumpThresholdMs: 15_000,
  });
  t.after(() => link.stop());

  // 1. clock_skew sets clockSkew and skips renew()
  link.start();
  await until(() => connects === 1 && link.state === "closed" && link.retryAt !== null);
  assert.ok(link.clockSkew !== null);
  assert.equal(renewCalls, 0);
  assert.equal(link.retryAt! - wall, 30_000);

  // 2. Subsequent normal 4401 clears clockSkew AND invokes renew() once
  mode = "denied";
  link.wake();
  await until(() => connects === 2 && renewCalls === 1 && link.state === "closed");
  assert.equal(link.clockSkew, null, "normal 4401 after clock_skew must clear clockSkew");

  // 3. clock_skew followed by 1006 network drop must clear clockSkew so bar doesn't keep stale "clock off"
  mode = "clock_skew";
  link.wake();
  await until(() => connects === 3 && link.state === "closed" && link.clockSkew !== null);
  mode = "drop1006";
  link.wake();
  await until(() => connects === 4 && link.state === "closed");
  assert.equal(link.clockSkew, null, "non-clock_skew 1006 close must clear clockSkew");

  // 4. Clock jump resets clockSkewBackoff back to step 0 (30s at r=1) instead of advancing to step 1 (60s)
  mode = "clock_skew";
  link.wake();
  await until(() => connects === 5 && link.state === "closed" && link.retryAt !== null);
  assert.equal(link.retryAt! - wall, 30_000, "step 0 = 30s");
  wall -= 60_000;
  await until(() => connects === 6 && link.state === "closed" && link.retryAt !== null);
  assert.equal(link.retryAt! - wall, 30_000, "clock jump must reset slow backoff back to step 0 (30s, not 60s)");

  // 5. stop() clears jump watcher so subsequent clock jump triggers 0 reconnects
  link.stop();
  wall += 600_000;
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(connects, 6, "stop() must clean up jump watcher");
});

test("AccountSession.schedule enters slow backoff on clock_skew and resets after a successful renewal", async () => {
  const keys = await generateDeviceKeys();
  const scheduledDelays: number[] = [];
  const callbacks: Array<() => void> = [];
  const origSetTimeout = globalThis.setTimeout;
  const origClearTimeout = globalThis.clearTimeout;
  globalThis.setTimeout = ((fn: () => void, ms?: number) => {
    scheduledDelays.push(ms ?? 0);
    callbacks.push(fn);
    return { unref: () => undefined } as unknown as ReturnType<typeof setTimeout>;
  }) as typeof setTimeout;
  globalThis.clearTimeout = (() => undefined) as typeof clearTimeout;

  try {
    let shouldFail = true;
    const api = {
      sessionChallenge: async () => new Uint8Array(32),
      deviceSession: async () => {
        if (shouldFail) throw new HubApiError(401, "clock_skew", "clock skew");
        return { account: "a-1", token: "fresh", expiresMs: Date.now() + 60_000, device: "d-1" };
      },
    } as unknown as HubApi;

    const session = new AccountSession(
      { account: "a-1", deviceId: "d-1", emit: () => undefined },
      {
        api,
        session: { account: "a-1", token: "stale", expiresMs: 0, device: "d-1" },
        keys,
        origin: "https://hub.test",
        deviceSignNote: { read: () => null, write: () => undefined },
        getRefusal: () => null,
        setRefusalValue: () => undefined,
        onKeepFresh: () => undefined,
        onStop: () => undefined,
        random: () => 0,
      } as never,
    );

    session.keepSessionFresh();
    // Initial schedule runs immediately (1000ms floor because expiresMs=0)
    assert.equal(scheduledDelays.length, 1);

    // Fire #1: hits clock_skew -> step 0 equal jitter with random=0 => 15_000ms (distinct from RENEW_RETRY_MS = 30_000ms!)
    callbacks.shift()!();
    await new Promise((r) => origSetTimeout(r, 30));
    assert.equal(scheduledDelays.at(-1), 15_000, "schedule step 0 on clock_skew must use ClockSkewBackoff (15s at r=0)");

    // Fire #2: hits clock_skew again -> step 1 => 30_000ms
    callbacks.shift()!();
    await new Promise((r) => origSetTimeout(r, 30));
    assert.equal(scheduledDelays.at(-1), 30_000, "schedule step 1 on clock_skew advances to 30s");

    // Fire #3: hits clock_skew again -> step 2 => 60_000ms (strictly > 30s RENEW_RETRY_MS!)
    callbacks.shift()!();
    await new Promise((r) => origSetTimeout(r, 30));
    assert.equal(scheduledDelays.at(-1), 60_000, "schedule step 2 on clock_skew advances to 60s");

    // Successful renewal resets backoff; next clock_skew starts at 15_000ms again
    shouldFail = false;
    await session.renewSession();
    shouldFail = true;
    // Force expiring again and fire scheduled timer
    callbacks.length = 0;
    scheduledDelays.length = 0;
    (session as unknown as { deps: { session: { expiresMs: number } } }).deps.session.expiresMs = 0;
    session.keepSessionFresh();
    callbacks.shift()!();
    await new Promise((r) => origSetTimeout(r, 30));
    assert.equal(scheduledDelays.at(-1), 15_000, "successful renewSession must reset slow backoff back to 15s");
    session.stopSession();
  } finally {
    globalThis.setTimeout = origSetTimeout;
    globalThis.clearTimeout = origClearTimeout;
  }
});

test("ClockSkewScreen parent re-render with fresh onRetry closure does not reset clock-jump baseline", async () => {
  let retries = 0;
  let wall = 1_700_000_600_000;
  const mono = 1_000;
  const now = () => wall;
  const monoFn = () => mono;
  const noopResume = () => () => undefined;

  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <ClockSkewScreen
          serverTimeMs={1_700_000_000_000}
          detectedAtMs={wall}
          onRetry={() => {
            retries++;
          }}
          now={now}
          mono={monoFn}
          resume={noopResume}
          jumpCheckMs={15}
        />
      </I18nextProvider>,
    );
  });

  // Drift +10s (below 15s threshold), then parent re-renders with a brand-new inline onRetry closure
  wall += 10_000;
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <ClockSkewScreen
          serverTimeMs={1_700_000_000_000}
          detectedAtMs={1_700_000_600_000}
          onRetry={() => {
            retries += 10;
          }}
          now={now}
          mono={monoFn}
          resume={noopResume}
          jumpCheckMs={15}
        />
      </I18nextProvider>,
    );
  });

  // Drift another +6s (total +16s from original baseline, only +6s since re-render) -> must still trigger the LATEST onRetry!
  wall += 6_000;
  await until(() => retries === 10, 1_500);
  assert.equal(retries, 10, "clock jump baseline must survive parent re-render and invoke latest onRetry");
});

test("Japanese clock skew copy uses compact natural spacing without stray spaces after units, while English keeps spaces", async () => {
  const renderScreen = (offsetMs: number) => {
    const now = 1_700_000_600_000;
    return renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <ClockSkewScreen serverTimeMs={now - offsetMs} detectedAtMs={now} onRetry={() => undefined} />
      </I18nextProvider>,
    );
  };
  const renderLocal = (link: Record<string, unknown>) => {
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
      <I18nextProvider i18n={i18n}>
        <QueryClientProvider client={client}>
          <DroppenSection />
        </QueryClientProvider>
      </I18nextProvider>,
    );
    client.clear();
    return html;
  };

  await i18n.changeLanguage("ja");
  const jaAheadMin = renderScreen(10 * 60_000);
  assert.ok(jaAheadMin.includes("約10分進んでいます"), `expected compact ja minutes ahead, got: ${jaAheadMin}`);
  assert.ok(!jaAheadMin.includes("約 10") && !jaAheadMin.includes("分 進"), "must not put spaces around Japanese minute unit");

  const jaBehindMin = renderScreen(-2 * 60_000);
  assert.ok(jaBehindMin.includes("約2分遅れています"), `expected compact ja minutes behind, got: ${jaBehindMin}`);

  const jaHubHours = renderLocal({
    running: true,
    connected: false,
    sinceMs: null,
    error: null,
    refused: "raw",
    refusalCode: "clock_skew",
    clockSkewMs: 3 * 3_600_000,
    serverTimeMs: 1_700_000_000_000,
    alarms: [],
  });
  assert.ok(jaHubHours.includes("約3時間進んでいるため"), `expected compact ja hours ahead, got: ${jaHubHours}`);

  const jaHubDays = renderLocal({
    running: true,
    connected: false,
    sinceMs: null,
    error: null,
    refused: "raw",
    refusalCode: "clock_skew",
    clockSkewMs: 2 * 86_400_000,
    serverTimeMs: 1_700_000_000_000,
    alarms: [],
  });
  assert.ok(jaHubDays.includes("約2日進んでいるため"), `expected compact ja days ahead, got: ${jaHubDays}`);

  const jaRelayBehind = renderLocal({
    running: true,
    connected: true,
    sinceMs: 1_700_000_000_000,
    error: null,
    refused: null,
    relayClockSkewMs: -2 * 60_000,
    relayServerTimeMs: 1_700_000_120_000,
    alarms: [],
  });
  assert.ok(jaRelayBehind.includes("約2分遅れているため"), `expected compact ja relay minutes behind, got: ${jaRelayBehind}`);

  await i18n.changeLanguage("en");
  assert.ok(renderScreen(10 * 60_000).includes("about 10 minutes ahead"), "English spacing must stay intact");
  assert.ok(renderScreen(-2 * 60_000).includes("about 2 minutes behind"), "English spacing must stay intact");
});
