// Hub `error { code: "too_many_connections" }` + close 4429: recognized strictly
// by `error.code`, surfaced in the cloud bar and banner without hardcoding any
// limit number, and cleared automatically when a retry reconnects.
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
const { HubLink } = await import("../src/lib/hub/link.js");
const { barState, ConnectionLabel } = await import("../src/features/cloud/cloud-bar.js");
const { TooManyConnectionsBanner } = await import("../src/features/cloud/too-many-tabs-banner.js");
const { ja } = await import("../src/i18n/ja.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
type SocketLike = import("../src/lib/hub/socket-link.js").SocketLike;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

class FakeSocket implements SocketLike {
  binaryType = "arraybuffer";
  readyState = 1;
  sent: (string | Uint8Array)[] = [];
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { code?: number; reason?: string; wasClean?: boolean }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;

  send(data: string | ArrayBufferLike | ArrayBufferView): void {
    this.sent.push(typeof data === "string" ? data : new Uint8Array(ArrayBuffer.isView(data) ? data.buffer : data));
  }

  close(code = 1000, reason = ""): void {
    this.readyState = 3;
    this.onclose?.({ code, reason, wasClean: true });
  }

  deliver(message: Record<string, unknown>): void {
    this.onmessage?.({ data: JSON.stringify(message) });
  }

  serverClose(code: number, reason = ""): void {
    this.readyState = 3;
    this.onclose?.({ code, reason, wasClean: true });
  }
}

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

function makeLink(sockets: FakeSocket[]) {
  const link = new HubLink({
    url: "wss://hub.test/v1/client",
    origin: "wss://hub.test",
    account: "a-tabs-1",
    deviceId: "d-tabs-1",
    token: "dev-session",
    signKey: {} as CryptoKey,
    makeSocket: () => {
      const s = new FakeSocket();
      sockets.push(s);
      return s;
    },
    random: () => 0.5,
  });
  return link;
}

test("error too_many_connections + close 4429 sets tooManyConnections, shows banner, and clears automatically on welcome", async (t) => {
  await i18next.changeLanguage("en");
  const sockets: FakeSocket[] = [];
  const link = await makeLink(sockets);
  t.after(() => link.stop());

  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18next}>
        <TooManyConnectionsBanner link={link} />
      </I18nextProvider>,
    );
  });

  link.start();
  assert.equal(sockets.length, 1);
  assert.equal(link.tooManyConnections, false);
  assert.equal(container.querySelector('[data-testid="too-many-connections-banner"]'), null);

  // Hub refuses the new connection with error too_many_connections followed by 4429 close.
  await act(async () => {
    sockets[0]!.deliver({
      t: "error",
      code: "too_many_connections",
      message: "this device has 4 connections open, as many as it may: close one (a tab) first",
    });
    sockets[0]!.serverClose(4429, "this device has 4 connections open, as many as it may: close one (a tab) first");
  });

  assert.equal(link.tooManyConnections, true);
  const banner = container.querySelector('[data-testid="too-many-connections-banner"]');
  assert.ok(banner, "banner renders after too_many_connections");
  assert.match(banner.textContent ?? "", /Too many Droppen pages are open\./);
  assert.doesNotMatch(banner.textContent ?? "", /\b4\b/, "never hardcodes a limit number");

  // Retry button wakes the link and starts a fresh socket.
  await act(async () => {
    banner.querySelector<HTMLButtonElement>('[data-testid="too-many-connections-retry"]')!.click();
  });
  assert.equal(sockets.length, 2, "retry triggers a new connection");

  // Once another tab closes and the retry succeeds with welcome, the banner disappears on its own.
  await act(async () => {
    sockets[1]!.deliver({ t: "welcome", account: "a-tabs-1", id: "d-tabs-1", chain_seq: 1 });
  });
  assert.equal(link.tooManyConnections, false);
  assert.equal(container.querySelector('[data-testid="too-many-connections-banner"]'), null, "banner clears automatically on reconnect");
});

test("close 4429 with too_many_attempts (or no error code) does not trigger tooManyConnections", async (t) => {
  const sockets: FakeSocket[] = [];
  const link = await makeLink(sockets);
  t.after(() => link.stop());

  link.start();
  sockets[0]!.deliver({ t: "error", code: "too_many_attempts", message: "too many attempts" });
  sockets[0]!.serverClose(4429, "too many attempts");
  assert.equal(link.tooManyConnections, false, "too_many_attempts is not too_many_connections");

  link.wake();
  assert.equal(sockets.length, 2);
  sockets[1]!.serverClose(4429, "this device has 4 connections open, as many as it may: close one (a tab) first");
  assert.equal(link.tooManyConnections, false, "4429 without error.code === too_many_connections does not match");
  await sleep(10);
});

test("barState and ConnectionLabel show tooManyTabs with warn signal and retry, and keep other hub closes as hubRetry", async () => {
  await i18next.changeLanguage("en");
  const copy = { loaded: true, hasCopy: true, freshestMs: Date.UTC(2026, 9, 15, 9, 30) };
  const base = { link: "closed" as const, presence: "online" as const, channel: "error" as const, mode: "offline" as const, copy, linkRetryAt: Date.now() + 12_000 };

  const tabs = barState({ ...base, tooManyConnections: true });
  assert.equal(tabs.label, "tooManyTabs");
  assert.equal(tabs.retryAt, base.linkRetryAt);

  const plain = barState({ ...base, tooManyConnections: false });
  assert.equal(plain.label, "hubRetry");

  let woke = 0;
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18next}>
        <ConnectionLabel label="tooManyTabs" retryAt={base.linkRetryAt} link={{ wake: () => void woke++ }} />
      </I18nextProvider>,
    );
  });
  const span = container.querySelector('[data-connection="tooManyTabs"]');
  assert.ok(span);
  assert.equal(span.getAttribute("data-signal"), "warn");
  assert.match(span.textContent ?? "", /too many tabs/);
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-testid="retry-now"]')!.click();
  });
  assert.equal(woke, 1, "clicking retry wakes the hub link");
});

test("too_many_connections strings are translated in zh-CN, zh-TW, and ja without hardcoding 4", () => {
  const keys = [
    "too many tabs",
    "Too many Droppen pages are open. Close another tab (or Droppen on another device) and this page will reconnect on its own.",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": zhCN, "zh-TW": zhTW, ja })) {
    for (const key of keys) {
      const val = (table as Record<string, string>)[key];
      assert.ok(val, `${lang} translates "${key}"`);
      assert.doesNotMatch(val, /\b4\b/, `${lang} does not hardcode 4`);
    }
  }
});
