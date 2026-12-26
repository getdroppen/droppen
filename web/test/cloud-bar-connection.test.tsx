// What the cloud bar says while the page is not live on the device
// (`features/cloud/cloud-bar.tsx`): which step a channel being opened is on,
// and — between tries, of the hub link or of the channel — that it cannot
// reach it and when it tries again, counting down; the countdown is the
// "retry now" button too. A refusal gets a short label of its own (the notice
// under the bar says it in full). Every new string is in every shipped
// language.
//
// The words are drawn with `react-dom/server`; the countdown and the button
// need a real DOM (jsdom), a clock the test moves, and a click.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach, mock } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { barState, ConnectionLabel, PathIndicator, RefusalNotice, secondsUntil } = await import("../src/features/cloud/cloud-bar.js");
const { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } = await import("../src/i18n/cloud-devices.js");
const { ja } = await import("../src/i18n/ja.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { makeI18n, pageDraw } = await import("./render.js");

const i18n = makeI18n({
  lng: "en",
  resources: {
    en: { translation: {} },
    "zh-CN": { translation: { ...cloudDevicesZhCN, ...zhCN } },
    "zh-TW": { translation: { ...cloudDevicesZhTW, ...zhTW } },
    ja: { translation: { ...cloudDevicesJa, ...ja } },
  },
  keySeparator: false,
  nsSeparator: false,
});
const draw = pageDraw(i18n);

const copy = { loaded: true, hasCopy: true, freshestMs: Date.UTC(2026, 9, 15, 9, 30) };
const base = { link: "open" as const, presence: "online" as const, channel: "error" as const, mode: "offline" as const, copy };

test("between tries the bar says when the next one is; a try under way, or a reason, says something else", () => {
  const hub = barState({ ...base, link: "closed", linkRetryAt: 5_000 });
  assert.deepEqual([hub.label, hub.retryAt], ["hubRetry", 5_000], "the hub link waits out its backoff");
  const dialling = barState({ ...base, link: "connecting" });
  assert.deepEqual([dialling.label, dialling.retryAt], ["hub", null], "a connection to the hub being made is not a wait");
  const device = barState({ ...base, channelRetryAt: 8_000 });
  assert.deepEqual([device.label, device.retryAt], ["deviceRetry", 8_000]);
  assert.equal(device.notice, true, "the copy's notice under it, as for any channel that keeps failing");
  const trying = barState({ ...base, channel: "connecting", channelRetryAt: 8_000 });
  assert.deepEqual([trying.label, trying.retryAt], ["connecting", null], "a try started before the backoff was out says its step");
  const plain = barState({ ...base, channel: "connecting" });
  assert.deepEqual([plain.label, plain.retryAt], ["connecting", null]);
  // What outranks a wait: live, the hub's word that the device is offline, a refusal, the hub link.
  assert.equal(barState({ ...base, channel: "open", mode: "live", linkRetryAt: 5_000, channelRetryAt: 8_000 }).label, "e2e");
  const offline = barState({ ...base, presence: "offline", channelRetryAt: 8_000 });
  assert.deepEqual([offline.label, offline.retryAt], ["offline", null], "the device is offline: nothing is retried, so nothing is counted down");
  assert.equal(barState({ ...base, refusal: "notAccepted", channelRetryAt: 8_000 }).label, "refused");
  assert.equal(barState({ ...base, link: "closed", linkRetryAt: 5_000, channelRetryAt: 8_000 }).label, "hubRetry", "the hub first: no channel is tried without it");
});

test("the countdown rounds up and never says 0 s while a try is still waited for", () => {
  assert.equal(secondsUntil(12_000, 0), 12);
  assert.equal(secondsUntil(12_000, 999), 12, "11.001 s left reads 12");
  assert.equal(secondsUntil(12_000, 1_000), 11);
  assert.equal(secondsUntil(12_000, 11_999), 1);
  assert.equal(secondsUntil(12_000, 12_000), 1, "due now: still 1 s, not 0");
  assert.equal(secondsUntil(12_000, 15_000), 1, "overdue (timers held in a background tab): still 1 s");
});

// The words are short enough to show whole at 390 px beside a short device
// name and the device switcher, in every language: the UI audit's cloud-bar
// fixture measures that.
test("the bar's words for each state, in English, Chinese and Japanese", () => {
  const now = Date.now();
  const say = (node: React.ReactElement, lng = "en") => draw(node, lng).replace(/<[^>]+>/g, " ").replace(/\s+/g, " ").trim();
  assert.equal(say(<ConnectionLabel label="hub" />), "reaching the hub…");
  assert.equal(say(<ConnectionLabel label="hubRetry" retryAt={now + 12_000} />), "no hub · retry 12 s");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "presence" }} />), "finding the device…");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "relay", city: null }} />), "reaching a relay…");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "relay", city: "tokyo" }} />), "Tokyo relay…");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "relay", city: "san-francisco" }} />), "San Francisco relay…");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "handshake" }} />), "handshake…");
  assert.equal(say(<ConnectionLabel label="connecting" />), "connecting…", "between steps");
  assert.equal(say(<ConnectionLabel label="deviceRetry" retryAt={now + 7_400} />), "no reply · retry 8 s");
  assert.equal(say(<ConnectionLabel label="offline" />), "device offline", "as before");
  // A refusal's short label: the notice under the bar says it in full, and so does the device switcher.
  assert.equal(say(<ConnectionLabel label="refused" />), "refuses this browser");
  assert.equal(say(<ConnectionLabel label="unconfirmed" />), "confirmation pending");
  assert.equal(say(<ConnectionLabel label="unsaved" />), "access not saved");
  assert.match(draw(<ConnectionLabel label="refused" />), /data-signal="warn"/);
  assert.equal(draw(<ConnectionLabel label="e2e" />), "", "live: no words, the path indicator says it");

  assert.equal(say(<ConnectionLabel label="hub" />, "zh-CN"), "正在连接云端…");
  assert.equal(say(<ConnectionLabel label="hubRetry" retryAt={now + 12_000} />, "zh-CN"), "连不上云端 · 12 秒后重试");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "presence" }} />, "zh-CN"), "正在查找设备…");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "relay", city: "tokyo" }} />, "zh-CN"), "正在连接东京中继…");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "relay", city: null }} />, "zh-CN"), "正在连接中继…");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "handshake" }} />, "zh-CN"), "握手中…");
  assert.equal(say(<ConnectionLabel label="deviceRetry" retryAt={now + 7_400} />, "zh-CN"), "连不上设备 · 8 秒后重试");
  assert.equal(say(<ConnectionLabel label="refused" />, "zh-CN"), "不接受这个浏览器");
  assert.equal(say(<ConnectionLabel label="unconfirmed" />, "zh-CN"), "等待确认");
  assert.equal(say(<ConnectionLabel label="unsaved" />, "zh-CN"), "存不下连接记录");

  assert.equal(say(<ConnectionLabel label="hubRetry" retryAt={now + 12_000} />, "ja"), "ハブ不通 · 12 秒で再試行");
  assert.equal(say(<ConnectionLabel label="connecting" step={{ kind: "relay", city: "san-francisco" }} />, "ja"), "サンフランシスコの中継…");
  assert.equal(say(<ConnectionLabel label="deviceRetry" retryAt={now + 15_600} />, "ja"), "応答なし · 16 秒で再試行");
  assert.equal(say(<ConnectionLabel label="refused" />, "ja"), "操作を受け付けません");
  assert.equal(say(<ConnectionLabel label="unconfirmed" />, "ja"), "確認待ち");
  assert.equal(say(<ConnectionLabel label="unsaved" />, "ja"), "記録を保存できません");

  const html = draw(<ConnectionLabel label="deviceRetry" retryAt={now + 7_400} />);
  assert.match(html, /<button type="button" data-testid="retry-now"[^>]*aria-label="retry now · next try in 8 s"/, "a real button, named for what it does and when the try comes");
  assert.match(html, /title="retry now · next try in 8 s"/);
  assert.match(draw(<ConnectionLabel label="deviceRetry" retryAt={now + 7_400} />, "zh-CN"), /aria-label="立即重试 · 8 秒后自动重试"/);
  assert.doesNotMatch(html, /outline-none/, "with the page's own focus ring");
  assert.doesNotMatch(draw(<ConnectionLabel label="connecting" step={{ kind: "handshake" }} />), /<button/, "nothing to retry while a try is under way");
  assert.match(draw(<ConnectionLabel label="offline" />), /data-signal="offline"/);
});

test("every new string is in every shipped language", () => {
  const keys = [
    "reaching the hub…",
    "no hub",
    "no reply",
    "finding the device…",
    "{{city}} relay…",
    "reaching a relay…",
    "handshake…",
    "retry {{n}} s",
    "retry now · next try in {{n}} s",
    "refuses this browser",
    "confirmation pending",
    "access not saved",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": zhCN, "zh-TW": zhTW, ja })) {
    for (const key of keys) {
      const value = (table as Record<string, string>)[key];
      assert.ok(value, `${lang} has "${key}"`);
      for (const slot of key.match(/\{\{\w+\}\}/g) ?? []) assert.ok(value.includes(slot), `${lang} keeps ${slot} in "${key}"`);
    }
  }
  // The relay's city is said in each language's own name for it.
  for (const table of [cloudDevicesZhCN, cloudDevicesZhTW, cloudDevicesJa]) assert.ok((table as Record<string, string>).Tokyo);
});

// ---------------------------------------------------------------------------
// The countdown and the button, in a DOM
// ---------------------------------------------------------------------------

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  mock.timers.reset();
});

async function mount(node: React.ReactElement): Promise<void> {
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>));
}

const button = () => container.querySelector<HTMLButtonElement>('[data-testid="retry-now"]');

test("the countdown ticks down once a second, on the second, and stays at 1 s until the try", async () => {
  void i18n.changeLanguage("en");
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 100_000 });
  await mount(<ConnectionLabel label="deviceRetry" retryAt={100_000 + 2_500} controller={{ poke: () => undefined }} />);
  const shown: string[] = [button()!.textContent!];
  const tick = async (ms: number) => {
    await act(async () => mock.timers.tick(ms));
    shown.push(button()!.textContent!);
  };
  await tick(499);
  await tick(1);
  await tick(999);
  await tick(1);
  await tick(1_000);
  await tick(5_000);
  assert.deepEqual(shown, ["retry 3 s", "retry 3 s", "retry 2 s", "retry 2 s", "retry 1 s", "retry 1 s", "retry 1 s"]);
  assert.equal(button()!.getAttribute("aria-label"), "retry now · next try in 1 s", "its name counts down with it");
});

test("\"retry now\" tries at once: the hub link's wake while the hub cannot be reached, the channel's poke while the device cannot", async () => {
  void i18n.changeLanguage("en");
  const calls: string[] = [];
  const link = { wake: () => void calls.push("wake") };
  const controller = { poke: () => void calls.push("poke") };
  const click = async () => {
    const b = button();
    assert.ok(b, "the button is there");
    assert.match(b.getAttribute("aria-label") ?? "", /^retry now · next try in [1-9]\d* s$/);
    await act(async () => void b.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  };

  await mount(<ConnectionLabel label="hubRetry" retryAt={Date.now() + 12_000} link={link} controller={controller} />);
  await click();
  assert.deepEqual(calls, ["wake"]);
  await act(async () => root!.unmount());

  await mount(<ConnectionLabel label="deviceRetry" retryAt={Date.now() + 8_000} link={link} controller={controller} />);
  await click();
  assert.deepEqual(calls, ["wake", "poke"]);
});

test("PathIndicator path-card renders a divider and 2C menu rows that preserve relay and log actions", async () => {
  void i18n.changeLanguage("en");
  const clicks: string[] = [];
  await mount(
    <PathIndicator
      paths={{ direct: false, relayRttMs: 38.4, directRttMs: null, relayProbeAgeMs: null, relayQuietMs: null, ups: 0, downs: 0, resent: 0, duplicates: 0 }}
      route={{ kind: "relay", relay: { id: "relay-1", city: "tokyo", region: "nrt", origin: "wss://relay-1.example", state: "up", load: 0.1 }, mode: "auto" }}
      onChangeRelay={() => void clicks.push("relay")}
      onConnectionLog={() => void clicks.push("log")}
    />,
  );
  const trigger = container.querySelector<HTMLButtonElement>('[data-path="relay"]');
  assert.ok(trigger, "path indicator trigger renders");
  await act(async () => void trigger.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  const card = window.document.querySelector<HTMLElement>('[data-testid="path-card"]');
  assert.ok(card, "path-card popover opens on click");
  assert.match(card.parentElement?.className ?? "", /\bp-px\b/, "popover overrides padding to p-px for concentric rows");
  assert.ok(card.querySelector('[role="separator"]'), "separator divides description lines from action menu rows");
  const buttons = [...card.querySelectorAll<HTMLButtonElement>("button")];
  assert.equal(buttons.length, 2, "Change relay and Connection log rows render");
  for (const btn of buttons) {
    assert.ok(btn.classList.contains("min-h-8"), "desktop menu row height is 32px");
    assert.ok(btn.classList.contains("pointer-coarse:min-h-11"), "touch menu row height is 44px");
    assert.ok(btn.classList.contains("rounded-sm"), "menu row uses concentric 4px radius");
    assert.ok(btn.classList.contains("px-[11px]"), "menu row uses 11px horizontal padding");
    assert.ok(btn.classList.contains("hover:bg-hover"), "menu row uses bg-hover on hover");
    assert.ok(btn.classList.contains("focus-visible:outline-2"), "menu row keeps 2px focus-visible ring");
  }
  await act(async () => void buttons[0]!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  assert.deepEqual(clicks, ["relay"]);

  // Reopen and click Connection log…
  await act(async () => void trigger.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  const logBtn = window.document.querySelector<HTMLButtonElement>('[data-testid="path-card-connection-log"]');
  assert.ok(logBtn, "Connection log button renders after reopen");
  await act(async () => void logBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  assert.deepEqual(clicks, ["relay", "log"]);
});

test("RefusalNotice hides raw relay reason in title and its Try again button retries on click", async () => {
  void i18n.changeLanguage("en");
  let retried = 0;
  let devicesOpened = 0;
  await mount(
    <RefusalNotice
      refusal={{ kind: "notAccepted", by: "relay", why: "the ticket does not name that device" }}
      limited={false}
      others={[]}
      onRetry={() => { retried++; }}
      onDevices={() => { devicesOpened++; }}
    />,
  );
  const banner = container.querySelector<HTMLElement>('[data-testid="channel-refused"]');
  assert.ok(banner, "refusal banner renders");
  assert.ok(
    banner.textContent?.includes("This device does not accept this browser yet. Try again; if it keeps happening, check my devices."),
    banner.textContent ?? "",
  );
  assert.ok(!banner.textContent?.includes("the ticket does not name that device"), "raw relay reason is not shown inline");
  const msg = banner.querySelector<HTMLElement>("span[title]");
  assert.equal(msg?.getAttribute("title"), "the ticket does not name that device", "raw relay reason kept in title");
  const retryBtn = banner.querySelector<HTMLButtonElement>('[data-testid="channel-refused-retry"]');
  assert.ok(retryBtn, "Try again button renders");
  assert.equal(retryBtn.textContent?.trim(), "Try again");
  await act(async () => void retryBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  assert.equal(retried, 1, "clicking Try again triggers retry");
  assert.equal(devicesOpened, 0);
});

test("RefusalNotice disables Try again while connecting, shows Trying again soon when throttled (including limited devices), and restores after", async () => {
  void i18n.changeLanguage("en");
  let retried = 0;
  const onRetry = () => { retried++; };
  const baseRefusal = { kind: "notAccepted" as const, by: "relay" as const, why: "the ticket does not name that device" };

  // 1. Connecting (not throttled): button disabled to prevent double-clicks, text stays "Try again".
  await mount(<RefusalNotice refusal={baseRefusal} limited={false} others={[]} retrying onRetry={onRetry} onDevices={() => undefined} />);
  let btn = container.querySelector<HTMLButtonElement>('[data-testid="channel-refused-retry"]')!;
  assert.equal(btn.disabled, true, "disabled while connecting");
  assert.equal(btn.textContent?.trim(), "Try again", "does not say Trying again soon when not throttled");
  await act(async () => void btn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  assert.equal(retried, 0, "disabled button does not fire click");

  // 2. Throttled: disabled with "Trying again soon…", in all 4 languages and for limited devices too.
  await act(async () => root!.render(
    <I18nextProvider i18n={i18n}>
      <RefusalNotice refusal={{ ...baseRefusal, throttled: true }} limited others={[]} onRetry={onRetry} onDevices={() => undefined} />
    </I18nextProvider>,
  ));
  btn = container.querySelector<HTMLButtonElement>('[data-testid="channel-refused-retry"]')!;
  assert.ok(container.textContent?.includes("This browser is a limited device of the account."), "limited device notice shown");
  assert.equal(btn.disabled, true, "disabled while throttled");
  assert.equal(btn.textContent?.trim(), "Trying again soon…");
  for (const [lang, expected] of [
    ["zh-CN", "稍后自动重试…"],
    ["zh-TW", "稍後自動重試…"],
    ["ja", "まもなく再試行します…"],
    ["en", "Trying again soon…"],
  ] as const) {
    await act(async () => void i18n.changeLanguage(lang));
    assert.equal(container.querySelector<HTMLButtonElement>('[data-testid="channel-refused-retry"]')?.textContent?.trim(), expected, `throttled label in ${lang}`);
  }

  // 3. Restored once real retry finishes without throttle: enabled again with "Try again".
  await act(async () => root!.render(
    <I18nextProvider i18n={i18n}>
      <RefusalNotice refusal={baseRefusal} limited={false} others={[]} retrying={false} onRetry={onRetry} onDevices={() => undefined} />
    </I18nextProvider>,
  ));
  btn = container.querySelector<HTMLButtonElement>('[data-testid="channel-refused-retry"]')!;
  assert.equal(btn.disabled, false, "re-enabled after throttle lifts");
  assert.equal(btn.textContent?.trim(), "Try again");
});
