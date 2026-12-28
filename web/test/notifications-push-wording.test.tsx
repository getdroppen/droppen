// Settings → Notifications: when Web Push is unsupported, an iPhone or iPad
// browser tab on a secure context explains how to add Droppen to the home
// screen first, while an insecure page (such as LAN/Tailscale http), an iOS
// standalone app, or any other unsupported browser shows the plain generic
// notice. Supporting browsers show neither notice.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { installLiveDom, waitFor, type FakeNode } from "./live-dom.js";

const container = installLiveDom({ act: true });

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { NotificationsSection, pushUnsupportedKind } = await import("../src/features/settings/settings-view.js");
const { ja } = await import("../src/i18n/ja.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { mq } = await import("../src/lib/machines/query.js");

const IOS_TAB_EN =
  "On an iPhone or iPad, notifications need Droppen on your home screen. Tap Share, then “Add to Home Screen”. Open Droppen from there (you may have to sign in again), then turn on push notifications in Settings.";
const GENERIC_EN =
  "Not available here. Notifications need a browser that supports web push, on an https page or on localhost.";
const REMOVED_OLD_KEY =
  "Unavailable here: push needs a service worker, which means a production build over https (or localhost).";

interface BrowserEnv {
  userAgent: string;
  platform: string;
  maxTouchPoints: number;
  standalone?: boolean;
  secure?: boolean;
  push: "unsupported" | "off" | "on";
}

function setBrowserEnv(env: BrowserEnv): void {
  const standalone = env.standalone ?? false;
  const secure = env.secure ?? true;
  Object.defineProperty(window, "isSecureContext", {
    configurable: true,
    writable: true,
    value: secure,
  });
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: query === "(display-mode: standalone)" ? standalone : false,
      media: query,
      addEventListener() {},
      removeEventListener() {},
    }),
  });

  const nav: Record<string, unknown> = {
    userAgent: env.userAgent,
    platform: env.platform,
    maxTouchPoints: env.maxTouchPoints,
    standalone,
  };
  if (env.push !== "unsupported") {
    nav.serviceWorker = {
      ready: Promise.resolve({
        pushManager: {
          getSubscription: async () => (env.push === "on" ? { endpoint: "https://push.example.test/sub" } : null),
        },
      }),
    };
    Object.defineProperty(window, "PushManager", {
      configurable: true,
      writable: true,
      value: function PushManager() {},
    });
    Object.defineProperty(window, "Notification", {
      configurable: true,
      writable: true,
      value: { permission: "default" },
    });
    Object.defineProperty(globalThis, "Notification", {
      configurable: true,
      writable: true,
      value: { permission: "default" },
    });
  } else {
    Reflect.deleteProperty(window, "PushManager");
    Reflect.deleteProperty(window, "Notification");
    Reflect.deleteProperty(globalThis, "Notification");
  }

  Object.defineProperty(window, "navigator", { configurable: true, writable: true, value: nav });
  Object.defineProperty(globalThis, "navigator", { configurable: true, writable: true, value: nav });
}

const text = () => (container as FakeNode).textContent ?? "";

async function renderNotifications(env: BrowserEnv, lang: "en" | "zh-CN" | "zh-TW" | "ja" = "en"): Promise<string> {
  setBrowserEnv(env);
  await i18n.changeLanguage(lang);
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, retryOnMount: false, staleTime: Infinity, gcTime: Infinity } },
  });
  client.setQueryData(mq(LOCAL, "notify-config"), { hasEndpoint: false, enabled: false });
  const root = createRoot(container as never);
  try {
    await act(async () => {
      root.render(
        <I18nextProvider i18n={i18n}>
          <QueryClientProvider client={client}>
            <NotificationsSection />
          </QueryClientProvider>
        </I18nextProvider>,
      );
    });
    await waitFor(() => !text().includes("…"));
    return text();
  } finally {
    await act(async () => root.unmount());
    client.clear();
  }
}

const IPHONE_UA = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
const IPAD_DESKTOP_UA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const ANDROID_UA = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
const DESKTOP_UA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

test("pushUnsupportedKind picks the iOS home-screen recipe only for unsupported non-standalone iOS tabs in a secure context", () => {
  assert.equal(pushUnsupportedKind("unsupported", { ios: true, standalone: false, secure: true }), "ios-tab");
  assert.equal(pushUnsupportedKind("unsupported", { ios: true, standalone: false, secure: false }), "generic");
  assert.equal(pushUnsupportedKind("unsupported", { ios: true, standalone: true, secure: true }), "generic");
  assert.equal(pushUnsupportedKind("unsupported", { ios: false, standalone: false, secure: true }), "generic");
  assert.equal(pushUnsupportedKind("unsupported", { ios: false, standalone: true, secure: true }), "generic");
  for (const state of ["loading", "denied", "off", "on"] as const) {
    assert.equal(pushUnsupportedKind(state, { ios: true, standalone: false, secure: true }), null, state);
    assert.equal(pushUnsupportedKind(state, { ios: false, standalone: false, secure: true }), null, state);
  }
});

test("iPhone and iPad browser tabs on a secure page show the Add-to-Home-Screen guidance when push is unsupported", async () => {
  const iphone = await renderNotifications({
    userAgent: IPHONE_UA,
    platform: "iPhone",
    maxTouchPoints: 5,
    standalone: false,
    secure: true,
    push: "unsupported",
  });
  assert.ok(iphone.includes(IOS_TAB_EN), iphone);
  assert.ok(!iphone.includes(GENERIC_EN), iphone);
  assert.doesNotMatch(iphone, /service worker/i);

  const ipad = await renderNotifications({
    userAgent: IPAD_DESKTOP_UA,
    platform: "MacIntel",
    maxTouchPoints: 5,
    standalone: false,
    secure: true,
    push: "unsupported",
  });
  assert.ok(ipad.includes(IOS_TAB_EN), ipad);
  assert.ok(!ipad.includes(GENERIC_EN), ipad);
});

test("iPhone browser tab on an insecure page (http) shows the generic notice instead of the home-screen recipe", async () => {
  const rendered = await renderNotifications({
    userAgent: IPHONE_UA,
    platform: "iPhone",
    maxTouchPoints: 5,
    standalone: false,
    secure: false,
    push: "unsupported",
  });
  assert.ok(rendered.includes(GENERIC_EN), rendered);
  assert.ok(!rendered.includes(IOS_TAB_EN), rendered);
});

test("iPhone opened from the home screen still lacking push shows the generic notice", async () => {
  const rendered = await renderNotifications({
    userAgent: IPHONE_UA,
    platform: "iPhone",
    maxTouchPoints: 5,
    standalone: true,
    secure: true,
    push: "unsupported",
  });
  assert.ok(rendered.includes(GENERIC_EN), rendered);
  assert.ok(!rendered.includes(IOS_TAB_EN), rendered);
});

test("Android and desktop browsers lacking push show the generic notice", async () => {
  const android = await renderNotifications({
    userAgent: ANDROID_UA,
    platform: "Linux armv8l",
    maxTouchPoints: 5,
    standalone: false,
    secure: true,
    push: "unsupported",
  });
  assert.ok(android.includes(GENERIC_EN), android);
  assert.ok(!android.includes(IOS_TAB_EN), android);

  const desktop = await renderNotifications({
    userAgent: DESKTOP_UA,
    platform: "MacIntel",
    maxTouchPoints: 0,
    standalone: false,
    secure: true,
    push: "unsupported",
  });
  assert.ok(desktop.includes(GENERIC_EN), desktop);
  assert.ok(!desktop.includes(IOS_TAB_EN), desktop);
});

test("browsers supporting push show neither unsupported notice", async () => {
  for (const push of ["off", "on"] as const) {
    const rendered = await renderNotifications({
      userAgent: IPHONE_UA,
      platform: "iPhone",
      maxTouchPoints: 5,
      standalone: true,
      secure: true,
      push,
    });
    assert.ok(!rendered.includes(IOS_TAB_EN), `${push}: no iOS tab notice`);
    assert.ok(!rendered.includes(GENERIC_EN), `${push}: no generic notice`);
    assert.ok(rendered.includes(push === "on" ? "enabled" : "disabled"), rendered);
  }
});

test("all four locales translate both unsupported notices and drop the old service-worker key", async () => {
  for (const [lang, table] of [
    ["zh-CN", zhCN],
    ["zh-TW", zhTW],
    ["ja", ja],
  ] as const) {
    assert.equal(Object.hasOwn(table, REMOVED_OLD_KEY), false, `${lang} dropped old key`);
    assert.equal(typeof (table as Record<string, string>)[IOS_TAB_EN], "string", `${lang} has iOS tab key`);
    assert.equal(typeof (table as Record<string, string>)[GENERIC_EN], "string", `${lang} has generic key`);
  }

  for (const [lang, expectedIos, expectedGeneric] of [
    ["en", IOS_TAB_EN, GENERIC_EN],
    [
      "zh-CN",
      "在 iPhone 和 iPad 上，要先把 Droppen 加到主屏幕才能收通知。点「分享」，再点「添加到主屏幕」。从主屏幕打开 Droppen（可能要再登录一次），再到设置里打开「推送通知」。",
      "这里用不了。通知需要支持网页推送的浏览器，并且网页要用 https 或 localhost 打开。",
    ],
    [
      "zh-TW",
      "在 iPhone 和 iPad 上，必須先把 Droppen 加入主畫面才能收通知。點「分享」，再點「加入主畫面」。從主畫面開啟 Droppen（可能需要重新登入），再到設定裡開啟「推播通知」。",
      "這裡無法使用。通知需要支援網頁推播的瀏覽器，並且網頁必須透過 https 或 localhost 開啟。",
    ],
    [
      "ja",
      "iPhone や iPad で通知を受け取るには、Droppen をホーム画面に追加する必要があります。共有ボタンをタップして「ホーム画面に追加」を選びます。ホーム画面から Droppen を開いて（再度ログインが必要になる場合があります）、設定で「プッシュ通知」をオンにしてください。",
      "ここでは利用できません。通知には、Web プッシュに対応したブラウザと、https または localhost で開いたページが必要です。",
    ],
  ] as const) {
    const iosText = await renderNotifications(
      { userAgent: IPHONE_UA, platform: "iPhone", maxTouchPoints: 5, standalone: false, secure: true, push: "unsupported" },
      lang,
    );
    assert.ok(iosText.includes(expectedIos), `${lang} iOS tab: ${iosText}`);

    const genericText = await renderNotifications(
      { userAgent: DESKTOP_UA, platform: "MacIntel", maxTouchPoints: 0, standalone: false, secure: true, push: "unsupported" },
      lang,
    );
    assert.ok(genericText.includes(expectedGeneric), `${lang} generic: ${genericText}`);
  }
});
