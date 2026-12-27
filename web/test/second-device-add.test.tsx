// Letting a second device in from this one, whichever of the two comes first
// (`features/cloud/add-chooser.tsx`, `add-device.tsx`, `qr.tsx`, `plan.tsx`,
// `pairing-screen.tsx`, `add-computer.tsx`).
//
// What these pin: the steps start on the new device and say what to sign in
// with there, by what the account has; each device opens on what it can do —
// a phone scans or shows a code, any other device types a code or shows a QR
// code; no camera, or none allowed, is said in the reader's words, never the
// browser's, with the code a click away; the notice of a new device leads to
// its code, already picked, and neither of its buttons adds it; and the
// one-time code's command goes to the share sheet from a phone that has one,
// and is copied elsewhere.
//
// A real DOM (jsdom), a camera and a share sheet that do as the test says.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

/** What `getUserMedia` does next. */
let camera: () => Promise<unknown> = async () => ({ getTracks: () => [] });
let asked = 0;
const media = { getUserMedia: () => (asked++, camera()) };
Object.defineProperty(window.navigator, "mediaDevices", { configurable: true, writable: true, value: media });
(window.HTMLMediaElement.prototype as unknown as { play: () => Promise<void> }).play = async () => undefined;
(globalThis as Record<string, unknown>).BarcodeDetector = class {
  static async getSupportedFormats() {
    return ["qr_code"];
  }
  async detect() {
    return [];
  }
};
Object.defineProperty(globalThis, "navigator", { configurable: true, value: window.navigator });

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { default: i18n } = await import("./i18n-all.js");
const { setHostMode } = await import("../src/lib/hub/hosts.js");
const { setHubShell } = await import("../src/features/machines/shells.js");
const { AddDevice, defaultAddMode } = await import("../src/features/cloud/add-device.js");
const { AddComputer, CodeRoundView, ENROLL_CODE_MS } = await import("../src/features/cloud/add-computer.js");
const { AddChooser } = await import("../src/features/cloud/add-chooser.js");
const { openAddBrowser } = await import("../src/features/cloud/devices-nav.js");
const { browserAsked } = await import("../src/features/cloud/devices-route.js");
const { FirstHostCard } = await import("../src/features/cloud/first-host.js");
const { defaultPairingMode } = await import("../src/features/cloud/pairing-screen.js");
const { RegistrationList } = await import("../src/features/cloud/plan.js");
const { cameraTrouble } = await import("../src/features/cloud/qr.js");
const { ShareButton } = await import("../src/features/cloud/share.js");
type AddDeviceProps = Parameters<typeof AddDevice>[0];

const UA = {
  iphone: "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
  android: "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/129.0.0.0 Mobile Safari/537.36",
  mac: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15",
  linux: "Mozilla/5.0 (X11; Linux x86_64; rv:131.0) Gecko/20100101 Firefox/131.0",
};
function on(userAgent: string, maxTouchPoints = 0) {
  Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: userAgent });
  Object.defineProperty(window.navigator, "maxTouchPoints", { configurable: true, value: maxTouchPoints });
}
on(UA.mac);
/** The system's share sheet: what it was given, or none here. */
const shareSheet = (share?: (data: unknown) => Promise<void>) => Object.defineProperty(window.navigator, "share", { configurable: true, value: share });

const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check: () => boolean, what: string): Promise<void> {
  const end = Date.now() + 15_000;
  while (!check()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await act(async () => sleep(10));
  }
}
const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const click = (el: Element | null) => act(async () => void el!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
const language = (lng: string) => act(async () => void (await i18n.changeLanguage(lng)));

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  on(UA.mac);
  shareSheet(undefined);
  camera = async () => ({ getTracks: () => [] });
  window.navigator.mediaDevices = media as never;
  setHostMode(null);
  setHubShell(null);
  browserAsked.set(null);
  await language("en");
});
async function show(node: React.ReactNode) {
  await act(async () => root?.unmount());
  root = createRoot(container);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  await act(async () => root!.render(<QueryClientProvider client={client}>{node}</QueryClientProvider>));
}

const link = new Proxy({ presence: new Map() } as Record<string, unknown>, { get: (t, k) => (k in t ? t[k as string] : () => () => undefined) }) as never;
/** How often a page read which devices show a code. */
let codeReads = 0;
/** An account with these devices showing a code, oldest first. */
function accountWith(codes: string[]) {
  return {
    account: "a-abcdefghijklmnop",
    deviceId: "d-0000000000000000",
    chain: null,
    session: { token: "t" },
    onChange: () => () => undefined,
    api: { pairings: async () => (codeReads++, codes).map((device, i) => ({ id: `p-${device}`, device, createdMs: Date.now() - 1_000 * (codes.length - i) })), closePairing: async () => undefined },
  } as unknown as AddDeviceProps["account"];
}

// ------------------------------------------------------------ the steps

test("adding a browser or phone: in order, the new device's side first, with what to sign in with there", async () => {
  setHostMode({ origin: "wss://api.example.test", app: "https://my.example.test", site: "https://www.example.test", apexMode: "move" }, "app");
  const steps = async (credentials?: { password: boolean; passkeys: number } | null) => {
    await show(<AddChooser credentials={credentials} onPick={() => undefined} onCancel={() => undefined} />);
    return [...at("new-browser-steps")!.children].map((s) => s.textContent!);
  };
  const all = await steps(null);
  assert.equal(all.length, 3);
  assert.equal(all[0], "1.On the new device, open my.example.test and sign in to this account with your e-mail and password, or your passkey.");
  assert.equal(all[1], "2.It then shows an 8-digit code, or a QR code.");
  assert.equal(all[2], "3.Back here, type the code or scan the QR code. Check that both devices show the same fingerprint, then add it.");
  assert.match((await steps({ password: true, passkeys: 0 }))[0]!, /with your e-mail and password\.$/, "no passkey on the account: none named");
  assert.match((await steps({ password: false, passkeys: 2 }))[0]!, /with your passkey\. If your passkey is not on it, set a password here first\.$/, "no password on the account: none asked for");
  assert.equal(at("new-browser-steps")!.closest("button")!.querySelector("ol,ul,li,p,div"), null, "a choice is a button: phrasing only");
  assert.doesNotMatch(container.textContent!, /Sign in to this account on it, then scan/, "no step waits on one after it");
});

// ------------------------------------------------------------ what each device opens on

test("a phone scans to add a device and shows a code to be added; any other device types a code, and shows a QR code", () => {
  for (const [ua, touch, add, pair] of [
    [UA.iphone, 5, "scan", "code"],
    [UA.android, 5, "scan", "code"],
    // An iPad asking for the desktop site calls itself a Mac, with touch.
    [UA.mac, 5, "scan", "code"],
    [UA.mac, 0, "code", "qr"],
    [UA.linux, 0, "code", "qr"],
  ] as const) {
    on(ua, touch);
    assert.equal(defaultAddMode(), add, `${ua} (${touch}): adding`);
    assert.equal(defaultPairingMode(), pair, `${ua} (${touch}): being added`);
  }
});

test("adding opens on this device's way; an asked-for one wins, and the others stay a tab away", async () => {
  const mode = () => at("add-device-pairing")!.dataset.mode;
  await show(<AddDevice account={accountWith([])} link={link} onDone={() => undefined} />);
  assert.equal(mode(), "code");
  assert.deepEqual([...container.querySelectorAll('[role="tab"]')].map((t) => t.textContent), ["enter a code", "scan its QR code", "paste its text"]);
  on(UA.iphone, 5);
  await show(<AddDevice account={accountWith([])} link={link} onDone={() => undefined} />);
  assert.equal(mode(), "scan");
  await show(<AddDevice account={accountWith([])} link={link} onDone={() => undefined} initialMode="code" />);
  assert.equal(mode(), "code");
});

// ------------------------------------------------------------ no camera

test("why there is no camera, by the error's name alone", () => {
  const named = (name: string) => new DOMException("Requested device not found", name);
  for (const [name, trouble] of [
    ["NotFoundError", "none"],
    ["OverconstrainedError", "none"],
    ["NotAllowedError", "denied"],
    ["SecurityError", "denied"],
    ["NotReadableError", "busy"],
    ["AbortError", "busy"],
    ["NotSupportedError", "unsupported"],
    ["TypeError", "failed"],
  ] as const) assert.equal(cameraTrouble(named(name)), trouble, name);
  for (const odd of [null, undefined, "no", new Error("x"), {}]) assert.equal(cameraTrouble(odd), "failed");
});

test("no camera, or none allowed: said in the reader's language, never in the browser's words, and the code is one click away", async () => {
  const warned: unknown[][] = [];
  const warn = console.warn;
  console.warn = (...args: unknown[]) => void warned.push(args);
  try {
    for (const [name, message, title, retry] of [
      ["NotFoundError", "Requested device not found", { en: "no camera found", "zh-CN": "没有找到摄像头", "zh-TW": "找不到相機", ja: "カメラが見つかりません" }, false],
      ["NotAllowedError", "Permission denied by system", { en: "the camera is not allowed", "zh-CN": "没有摄像头权限", "zh-TW": "沒有相機權限", ja: "カメラが許可されていません" }, true],
      ["NotReadableError", "Could not start video source", { en: "the camera did not start", "zh-CN": "摄像头没有启动", "zh-TW": "相機沒有啟動", ja: "カメラが起動しませんでした" }, true],
    ] as const) {
      camera = async () => {
        throw new DOMException(message, name);
      };
      for (const lng of LANGS) {
        await language(lng);
        await show(<AddDevice account={accountWith([])} link={link} onDone={() => undefined} initialMode="scan" />);
        await until(() => at("camera-off") !== null, `${name} (${lng})`);
        const said = at("camera-off")!.textContent!;
        assert.ok(said.includes(title[lng]), `${name} (${lng}): ${said}`);
        assert.ok(!container.textContent!.includes(message) && !container.textContent!.includes(name), `${name} (${lng}): the browser's words are not the reader's`);
        const spoken = at("camera-off")!.querySelector('[role="alert"]')!;
        assert.ok(spoken.textContent!.includes(title[lng]), "read out as it comes");
        assert.equal(spoken.querySelector("button"), null, "the words, not the buttons");
        assert.equal(at("camera-off")!.closest('[role="alert"],[role="status"]'), null);
        assert.equal(at("camera-retry") !== null, retry, `${name}: the camera again only where that can help`);
      }
      await click(at("camera-enter-code"));
      assert.equal(at("add-device-pairing")!.dataset.mode, "code", "on to the code, right here");
      assert.ok(container.querySelector('input[inputmode="numeric"]'), "its field");
    }
  } finally {
    console.warn = warn;
  }
  assert.ok(warned.length > 0, "the browser's own words are in the console, for a report");
});

test("the camera allowed after all: try again asks for it afresh; a browser with no camera at all says so without asking", async () => {
  const warn = console.warn;
  console.warn = () => undefined;
  try {
    camera = async () => {
      throw new DOMException("Permission denied", "NotAllowedError");
    };
    await show(<AddDevice account={accountWith([])} link={link} onDone={() => undefined} initialMode="scan" />);
    await until(() => at("camera-off") !== null, "not allowed");
    camera = async () => ({ getTracks: () => [] });
    const before = asked;
    await click(at("camera-retry"));
    await until(() => container.querySelector("video") !== null, "the camera again");
    assert.equal(asked, before + 1);
    window.navigator.mediaDevices = undefined as never;
    await show(<AddDevice account={accountWith([])} link={link} onDone={() => undefined} initialMode="scan" />);
    await until(() => at("camera-off")?.dataset.trouble === "unsupported", "no camera here at all");
    assert.equal(asked, before + 1, "nothing to ask");
    assert.ok(at("camera-enter-code"));
  } finally {
    console.warn = warn;
  }
});

// ------------------------------------------------------------ a new device's notice

test("a new device's notice: “add it” goes to the code that device shows, “hide this” only puts the line away", async () => {
  const hidden: string[] = [];
  const selected: (string | null)[] = [];
  setHubShell({ kind: "hub", select: (key: string | null) => void selected.push(key) } as never);
  const alerts = [{ device: "d-new", createdMs: Date.now() - 60_000 }];
  await show(<RegistrationList alerts={alerts} onAdd={(device) => openAddBrowser({ mode: "code", device })} onDismiss={(d) => void hidden.push(d)} />);
  const spoken = at("registered-d-new")!.querySelector('[role="alert"]')!;
  assert.match(spoken.textContent!, /^A new device signed in to your account/);
  assert.equal(spoken.querySelector("button"), null, "the words are read out, not the buttons");
  assert.equal(at("registered-devices")!.closest('[role="alert"]'), null);
  await click(at("registered-hide"));
  assert.deepEqual(hidden, ["d-new"]);
  assert.equal(browserAsked.get(), null, "hiding it opens nothing");
  assert.deepEqual(selected, []);
  await click(at("registered-add"));
  const ask = browserAsked.get()!;
  assert.deepEqual([ask.mode, ask.device], ["code", "d-new"]);
  assert.deepEqual(selected, [null], "on 「我的设备」");
  assert.deepEqual(hidden, ["d-new"], "adding it does not put the line away: that is for once it is added");
  // Asked for again, it is a new ask: the page opens afresh.
  await click(at("registered-add"));
  assert.ok(browserAsked.get()!.n > ask.n);
});

test("the device the notice was about has its code picked, over a newer one; a pick by hand stays", async () => {
  const picked = () => container.querySelector<HTMLInputElement>('input[type="radio"]:checked')?.parentElement?.textContent ?? "";
  await show(<AddDevice account={accountWith(["d-new", "d-later"])} link={link} onDone={() => undefined} initialMode="code" device="d-new" focusCode />);
  await until(() => container.querySelectorAll('input[type="radio"]').length === 2, "the codes shown");
  assert.match(picked(), /^d-new/);
  assert.equal(window.document.activeElement, container.querySelector('input[inputmode="numeric"]'), "ready to type");
  await click(container.querySelectorAll('input[type="radio"]')[1]!);
  assert.match(picked(), /^d-later/);
  // The list is read again every few seconds: what the person picked is left alone.
  const read = codeReads;
  await until(() => codeReads >= read + 2, "read twice more, the first of them shown");
  assert.match(picked(), /^d-later/);
  // Nobody asked for one in particular: the newest, as before.
  await show(<AddDevice account={accountWith(["d-new", "d-later"])} link={link} onDone={() => undefined} initialMode="code" />);
  await until(() => container.querySelectorAll('input[type="radio"]').length === 2, "the codes shown");
  assert.match(picked(), /^d-later/);
});

// ------------------------------------------------------------ the one-time code

const none: never[] = [];
const machines = { get: () => none, subscribe: () => () => undefined };
function guide() {
  const account = { ...(accountWith([]) as object), isAdmin: true, standing: "active", chain: { isV3: false, hosts: () => [], allDevices: () => [] } };
  (account as { api: Record<string, unknown> }).api = { me: () => new Promise(() => undefined) };
  setHubShell({ kind: "hub", account, home: "m-none", lastShown: null, machines: () => machines, machine: () => null, select: () => undefined } as never);
  return <AddComputer account={account as never} link={link} origin="wss://example.test" onDone={() => undefined} />;
}

test("a device that runs AI: two ways side by side, each with who it is for; a phone has the one-time code first", async () => {
  await show(guide());
  const order = () => [...container.querySelectorAll('[data-testid^="add-way-"]')].map((e) => (e as HTMLElement).dataset.testid);
  assert.deepEqual(order(), ["add-way-app", "add-way-code"]);
  assert.equal(at("add-way-app")!.parentElement, at("add-way-code")!.parentElement, "beside each other");
  assert.ok(at("add-way-code")!.contains(at("add-computer-code")));
  assert.match(at("add-way-code")!.textContent!, /For Linux, a server, or any device whose browser you would rather not sign in on\./);
  assert.match(at("add-way-app")!.textContent!, /For a Mac or a Linux desktop\./);
  /** The columns where the two stand side by side, and which way has the rule between them. */
  const wide = () => ({
    columns: /md:grid-cols-\[minmax\(0,(\d)fr\)_minmax\(0,(\d)fr\)\]/.exec(at("add-ways")!.className)!.slice(1).join(":"),
    ruled: [...container.querySelectorAll<HTMLElement>('[data-testid^="add-way-"]')].filter((e) => /\bmd:border-l\b/.test(e.className)).map((e) => e.dataset.testid),
  });
  assert.deepEqual(wide(), { columns: "3:2", ruled: ["add-way-code"] });
  on(UA.iphone, 5);
  await show(guide());
  assert.deepEqual(order(), ["add-way-code", "add-way-app"]);
  // On its side, or a tablet: the App's three steps keep the wider column, and the rule stays between the two.
  assert.deepEqual(wide(), { columns: "2:3", ruled: ["add-way-app"] });
});

const round = () => (
  <CodeRoundView
    state={{ kind: "waiting", code: { accountFingerprint: new Uint8Array(16), secret: new Uint8Array(16).fill(7) }, deadline: 1_800_000_000_000 + ENROLL_CODE_MS }}
    hubUrl="https://example.test"
    now={1_800_000_000_000}
    onNewCode={() => undefined}
    onCancel={() => undefined}
  />
);

test("the one-time code's command: shared from a phone with a share sheet — and to whom not to — copied anywhere else", async () => {
  const shared: { title?: string; text?: string; url?: string }[] = [];
  const sheet = async (data: unknown) => void shared.push(data as never);
  // Not a phone: copied, sheet or not.
  shareSheet(sheet);
  await show(round());
  assert.equal(at("enroll-share"), null);
  const command = at("enroll-command")!.textContent!;
  assert.match(command, /DROPPEN_CODE=RH1-/);
  // A phone without one.
  on(UA.iphone, 5);
  shareSheet(undefined);
  await show(round());
  assert.equal(at("enroll-share"), null);
  assert.ok(container.textContent!.includes("copy command"));
  // A phone with one: the whole command, as text, and a word on who may have it.
  shareSheet(sheet);
  await show(round());
  assert.ok(at("enroll-share-note")!.textContent!.startsWith("Send it only to yourself"));
  assert.ok(container.textContent!.includes("copy command"), "copying stays");
  await click(at("enroll-share"));
  assert.deepEqual(shared, [{ title: "Set up Droppen", text: command }]);
});

test("the share sheet closed by the person is no failure; refused, the page leaves it to its copy button", async () => {
  let failed = 0;
  let closed = 0;
  const button = <ShareButton url="https://example.test" title="t" label="share" testId="share" onFailed={() => void failed++} />;
  shareSheet(async () => {
    closed++;
    throw new DOMException("closed", "AbortError");
  });
  await show(button);
  await click(at("share"));
  shareSheet(async () => {
    throw new DOMException("no", "NotAllowedError");
  });
  await click(at("share"));
  // The answers come in the order they were asked for: the closed one was heard before the refused one.
  await until(() => failed > 0, "the refusal heard");
  assert.deepEqual([closed, failed], [1, 1], "closing it was no failure");
  // The command's page then has its copy button alone.
  on(UA.android, 5);
  await show(round());
  await click(at("enroll-share"));
  await until(() => at("enroll-share") === null, "the share button gone");
  assert.ok(container.textContent!.includes("copy command"));
});

test("just signed up on a phone: the one-time code is offered beside the link to share", async () => {
  let codes = 0;
  await show(<FirstHostCard onGuide={() => undefined} onCode={() => void codes++} pairWith={() => null} hints={{ userAgent: UA.iphone, maxTouchPoints: 5 }} share={false} />);
  assert.ok(at("first-host-phone"));
  await click(at("first-host-code"));
  assert.equal(codes, 1);
});
