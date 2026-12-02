// A session's name in a message from another session, and the card it opens,
// driven in a real DOM (jsdom): the card is named by its title for assistive
// technology, in its popover (a tap on a touch screen, or a sender no session
// answers to) and in its hover card (a link, on a desktop), where the open
// card also describes the link.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";

const { window, document, container } = installJsdom();
for (const name of ["AbortController", "AbortSignal"]) {
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value: (window as unknown as Record<string, unknown>)[name] });
}
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

// After the DOM: react-dom and Base UI look at the page as they load.
const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { homeMachine, openMachine } = await import("../src/lib/machines/registry.js");
const { SessionName } = await import("../src/features/sessions/peer-message.js");

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

// The machine the card asks for a peek: it has none to give.
openMachine(homeMachine(), {
  fetch: async () => Response.json({ error: "not here" }, { status: 404 }),
  socketUrl: async (path: string) => path,
  openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
} as never);

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
});

async function render(node: React.ReactNode): Promise<void> {
  root = createRoot(container);
  await act(async () =>
    root!.render(
      <I18nextProvider i18n={i18n}>
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>{node}</QueryClientProvider>
      </I18nextProvider>,
    ),
  );
}

const settle = (ms = 30) => act(async () => void (await new Promise((r) => setTimeout(r, ms))));

/** The text of what `el`'s `aria-labelledby` names. */
function labelOf(el: Element): string {
  const ids = (el.getAttribute("aria-labelledby") ?? "").split(/\s+/).filter(Boolean);
  return ids.map((id) => document.getElementById(id)?.textContent ?? "").join(" ").trim();
}

test("the popover card is a dialog named by its title", async () => {
  await render(<SessionName target={null} label="terminal-peer" envelopeRef="uds:/tmp/peer.sock" />);
  const name = container.querySelector<HTMLButtonElement>("button[data-session-name]");
  assert.ok(name, "a sender no session answers to is a button");
  await act(async () => {
    name.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
  const dialog = document.querySelector('[role="dialog"][data-session-card-popup]');
  assert.ok(dialog, "the card opens as a dialog");
  assert.equal(labelOf(dialog), "terminal-peer", "named by the card's title");
  assert.match(dialog.textContent ?? "", /not in this device's session list/);
});

test("the hover card is a group named by its title, and while open it describes the link", async () => {
  await render(<SessionName target={{ source: "claude", id: "7d1e" }} label="@builder" envelopeRef="claude/7d1e" />);
  const link = container.querySelector<HTMLAnchorElement>("a[data-session-name]");
  assert.ok(link, "a session of this device is a link");
  assert.equal(link.getAttribute("href"), "/sessions/claude/7d1e");
  assert.equal(link.getAttribute("aria-describedby"), null, "nothing to describe it while the card is closed");
  await act(async () => {
    link.dispatchEvent(new window.MouseEvent("mouseenter", { bubbles: false }));
    link.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    link.dispatchEvent(new window.MouseEvent("mousemove", { bubbles: true }));
  });
  await settle(700);
  const card = document.querySelector('[role="group"][data-session-card-popup]');
  assert.ok(card, "the hover card opens");
  assert.equal(labelOf(card), "@builder", "named by the card's title");
  const described = link.getAttribute("aria-describedby");
  assert.ok(described && document.getElementById(described), "the open card describes the link");
  assert.match(document.getElementById(described!)!.textContent ?? "", /@builder/);
});
