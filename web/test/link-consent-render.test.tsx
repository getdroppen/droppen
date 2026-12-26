// The /link consent page (S1-4, docs/local-aggregator.md §4.3 step 4) has no
// 「可管理账号」 switch any more. The computer that asks runs AI, so it is
// added as a device that runs AI and never as a full device (review D1) —
// there is nothing to choose. The page is driven as the browser would: the
// computer's page sends its request, the person clicks "add this device".
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { LinkDoneView, LinkFlow, startHandshake } from "../src/features/link/link-popup.js";
import { setHostMode } from "../src/lib/hub/hosts.js";
import type { CloudAccount } from "../src/lib/hub/account.js";
import type { HubLink } from "../src/lib/hub/link.js";
import { makeI18n } from "./render.js";

type El = React.ReactElement<Record<string, unknown>>;

/** Every element in a tree a component returned (not rendered further). */
function elements(node: unknown, out: El[] = []): El[] {
  if (Array.isArray(node)) for (const n of node) elements(n, out);
  else if (node && typeof node === "object" && "props" in node) {
    out.push(node as El);
    elements((node as El).props.children, out);
  }
  return out;
}

test("the consent page asks nothing about what the device may do, and adds it with admin false", async () => {
  const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } }, keySeparator: false, nsSeparator: false });
  // The computer's page that opened the popup (on this device's loopback), and the popup's window.
  const posted: { t: string }[] = [];
  const opener = { postMessage: (message: { t: string }) => void posted.push(message) };
  const listeners: ((event: MessageEvent) => void)[] = [];
  const win = { opener, addEventListener: (_: string, listener: (event: MessageEvent) => void) => void listeners.push(listener) } as unknown as Window;
  const g = globalThis as Record<string, unknown>;
  const saved = { window: g.window, location: g.location };
  g.window = win;
  g.location = { origin: "https://droppen.app" };
  try {
    startHandshake(win);
    const request = { t: "rh-link/request", v: 1, nonce: "0".repeat(32), machine: { hostname: "studio", signKey: "ab".repeat(32), dhKey: "cd".repeat(32) }, aggregator: null, aggregate: false };
    for (const listener of listeners) listener({ source: opener, origin: "http://127.0.0.1:5173", data: request } as unknown as MessageEvent);

    // An account that records what adding asks the hub for, and stops there.
    const enrollments: unknown[][] = [];
    const account = {
      account: "acct-1",
      session: { token: "tok" },
      api: { me: async () => ({ account: "acct-1", email: { address: "me@example.test" }, plan: null, chainSeq: 0, chainV3: null, machines: [], devices: [] }) },
      chain: { isV3: false },
      startEnrollment: async () => ({ accountFingerprint: new Uint8Array(16), secret: new Uint8Array(16) }),
      completeEnrollment: async (...args: unknown[]) => {
        enrollments.push(args);
        throw new Error("stop here");
      },
    } as unknown as CloudAccount;
    const link = new Proxy({ presence: new Map() } as Record<string, unknown>, { get: (t, k) => (k in t ? t[k as string] : () => () => undefined) }) as unknown as HubLink;

    let tree: El[] = [];
    function Probe() {
      const out = LinkFlow({ account, link });
      tree = elements(out);
      return out;
    }
    const html = renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <Probe />
      </I18nextProvider>,
    );
    assert.match(html, /data-testid="link-consent"/, html);
    assert.match(html, /data-testid="link-runs-ai"/, "it says the device runs AI");
    assert.doesNotMatch(html, /role="switch"|type="checkbox"|link-manages|manage the account|full device/, "nothing to choose, nothing said about it");

    // "add this device": the code goes to the computer's page, and the enrollment is asked for as a device that is not a full device.
    const add = tree.find((e) => e.type === "button" && e.props["data-testid"] === "link-confirm");
    assert.ok(add, "add this device");
    assert.equal(add.props.disabled, false);
    (add.props.onClick as () => void)();
    for (let i = 0; i < 50 && enrollments.length === 0; i++) await new Promise((resolve) => setTimeout(resolve, 0));
    assert.equal(enrollments.length, 1, "the enrollment was asked for");
    assert.deepEqual(enrollments[0]![4], { writable: false, admin: false });
    assert.ok(posted.some((m) => m.t === "rh-link/code"), "the code went to the computer's page");
  } finally {
    g.window = saved.window;
    g.location = saved.location;
  }
});

test("after joining, the popup stays open with the phone next step, QR code, and open-in-tab action", () => {
  const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } }, keySeparator: false, nsSeparator: false });
  const g = globalThis as Record<string, unknown>;
  const saved = { window: g.window, location: g.location };
  setHostMode({ origin: "wss://api.example.test", app: "https://my.example.test", site: "https://www.example.test", apexMode: "move" }, "app");
  try {
    let opened: { url: string; target: string; tab: { opener: unknown } } | null = null;
    let closed = 0;
    let assigned: string | null = null;
    const win = {
      open: (url: string, target: string) => {
        const tab = { opener: "self" as unknown };
        opened = { url, target, tab };
        return tab;
      },
      close: () => {
        closed++;
      },
    };
    g.window = win;
    g.location = { origin: "https://my.example.test", assign: (url: string) => void (assigned = url) };

    let tree: El[] = [];
    function Probe(props: Parameters<typeof LinkDoneView>[0]) {
      const out = LinkDoneView(props);
      tree = elements(out);
      return out;
    }

    const html = renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <Probe machine="m-studio" already={false} />
      </I18nextProvider>,
    );
    assert.match(html, /data-testid="link-done"/);
    assert.match(html, /This device has joined your account \(m-studio\)/);
    assert.doesNotMatch(html, /this window closes/, "must not promise auto-close");
    assert.match(html, /On your phone, open my\.example\.test and sign in with the same account\./);
    assert.match(html, /Then approve your phone in my devices on this device\./);
    assert.match(html, /data-testid="link-next-url"[^>]*>my\.example\.test</);
    assert.match(html, /data-testid="link-open-devices"/);
    assert.match(html, /data-testid="link-close"/);

    // Clicking "open my devices" in a popup opens /devices in a normal tab, detaches opener, and closes the popup.
    const openLink = tree.find((e) => e.type === "a" && e.props["data-testid"] === "link-open-devices");
    assert.ok(openLink, "primary link to my devices");
    assert.equal(openLink.props.href, "/devices");
    let prevented = false;
    (openLink.props.onClick as (e: Record<string, unknown>) => void)({
      button: 0,
      metaKey: false,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      preventDefault: () => void (prevented = true),
    });
    assert.equal(prevented, true);
    assert.equal(opened?.url, "/devices");
    assert.equal(opened?.target, "_blank");
    assert.equal(opened?.tab.opener, null, "detaches opener on the new tab");
    assert.equal(closed, 1, "closes the popup after opening the tab");
    assert.equal(assigned, null);

    // When the browser blocks opening a new tab, fall back to navigating in place without closing.
    win.open = () => null as never;
    (openLink.props.onClick as (e: Record<string, unknown>) => void)({
      button: 0,
      metaKey: false,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      preventDefault: () => undefined,
    });
    assert.equal(assigned, "/devices");
    assert.equal(closed, 1, "does not close when tab was blocked");

    // Clicking the secondary close button closes the popup.
    const closeBtn = tree.find((e) => e.type === "button" && e.props["data-testid"] === "link-close");
    assert.ok(closeBtn);
    (closeBtn.props.onClick as () => void)();
    assert.equal(closed, 2);

    // Browser hand-off tab: keeps the tab-close copy and hides the close button (window.close cannot close user tabs).
    const handoffHtml = renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <Probe machine="m-studio" already={false} handoff />
      </I18nextProvider>,
    );
    assert.match(handoffHtml, /Go back to Droppen on that device: it comes online in a moment\. You can close this tab\./);
    assert.doesNotMatch(handoffHtml, /data-testid="link-close"/);
    assert.match(handoffHtml, /data-testid="link-open-devices"/);

    // Passkey accounts that do not require approval omit the approval line.
    const autoHtml = renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <Probe machine="m-studio" already={false} needsApproval={false} />
      </I18nextProvider>,
    );
    assert.match(autoHtml, /On your phone, open my\.example\.test and sign in with the same account\./);
    assert.doesNotMatch(autoHtml, /Then approve your phone/);
  } finally {
    setHostMode(null);
    g.window = saved.window;
    g.location = saved.location;
  }
});
