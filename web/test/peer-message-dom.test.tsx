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
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { homeMachine, openMachine } = await import("../src/lib/machines/registry.js");
const { PeerMessageRow, PeerReceiptLine, SessionName } = await import("../src/features/sessions/peer-message.js");
const { crossSessionOf } = await import("../src/features/sessions/cross-session.js");
import type { components } from "../src/api/schema.js";
import { transcriptItem } from "./session-fixtures.js";

type SessionSummary = components["schemas"]["SessionSummary"];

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

async function render(node: React.ReactNode, sessions?: SessionSummary[]): Promise<void> {
  root = createRoot(container);
  const feed = sessions ? createGlobalFeedStore(LOCAL, { connected: true, settings: null, sessions }) : null;
  const wrapped = feed ? <GlobalFeedContext.Provider value={feed}>{node}</GlobalFeedContext.Provider> : node;
  await act(async () =>
    root!.render(
      <I18nextProvider i18n={i18n}>
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>{wrapped}</QueryClientProvider>
      </I18nextProvider>,
    ),
  );
}

const sessionRow = (extra: Partial<SessionSummary> & Pick<SessionSummary, "source" | "id" | "title">): SessionSummary =>
  ({
    cwd: "/home/demo/work/parser",
    updatedAt: "2026-12-02T03:15:00.000Z",
    status: "idle",
    activity: "idle",
    resident: null,
    asking: false,
    scope: "owned",
    ...extra,
  }) as SessionSummary;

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

test("PeerMessageRow shows the Droppen session title for Claude, Codex, and ACP senders without duplicating prefixes", async () => {
  const sessions: SessionSummary[] = [
    sessionRow({ source: "claude", id: "7d1e", title: "Fix the parser's escape handling", agentName: "builder" }),
    sessionRow({ source: "codex", id: "4c8a", title: "Check parser edge cases" }),
    sessionRow({ source: "acp", id: "9711", title: "Review fix/parser-escape", acpAgent: "agy" }),
  ];
  const claudeMsg = crossSessionOf('<cross-session-message from="claude/7d1e" from-name="@builder" hop="1">\n\nReady.\n</cross-session-message>')!;
  const codexMsg = crossSessionOf('<cross-session-message from="codex/4c8a" from-name="codex: Check parser edge cases" hop="1">\n\nChecked.\n</cross-session-message>')!;
  const acpMsg = crossSessionOf('<cross-session-message from="acp/9711" from-name="agy: Review fix/parser-escape" hop="1">\n\nLooks good.\n</cross-session-message>')!;

  await render(
    <div>
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={claudeMsg} inBubble={false} />
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={codexMsg} inBubble={false} />
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={acpMsg} inBubble={false} />
    </div>,
    sessions,
  );

  const names = [...container.querySelectorAll<HTMLAnchorElement>("a[data-session-name]")].map((el) => el.textContent);
  assert.deepEqual(names, ["Fix the parser's escape handling", "Check parser edge cases", "Review fix/parser-escape"]);
  const heads = [...container.querySelectorAll("[data-peer-head]")].map((el) => el.textContent ?? "");
  assert.doesNotMatch(heads[0]!, /@builder/);
  assert.doesNotMatch(heads[1]!, /codex:/);
  assert.doesNotMatch(heads[2]!, /agy:/);
});

test("PeerMessageRow and its hover card fall back to from-name when the listed title is (untitled) or blank", async () => {
  const sessions: SessionSummary[] = [
    sessionRow({ source: "claude", id: "u1", title: "(untitled)", agentName: "triage" }),
    sessionRow({ source: "claude", id: "u2", title: "   ", agentName: "helper" }),
  ];
  const untitledMsg = crossSessionOf('<cross-session-message from="claude/u1" from-name="@triage" hop="1">\n\nInvestigating.\n</cross-session-message>')!;
  const blankMsg = crossSessionOf('<cross-session-message from="claude/u2" from-name="@helper" hop="1">\n\nStanding by.\n</cross-session-message>')!;
  const emptyFromMsg = { from: "   ", ref: "claude/u1", body: "Ping", status: null, subject: null };

  await render(
    <div>
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={untitledMsg} inBubble={false} />
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={blankMsg} inBubble={false} />
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={emptyFromMsg} inBubble={false} />
    </div>,
    sessions,
  );

  const links = [...container.querySelectorAll<HTMLAnchorElement>("a[data-session-name]")];
  assert.deepEqual(
    links.map((el) => el.textContent),
    ["@triage", "@helper", "claude/u1"],
  );

  await act(async () => {
    links[0]!.dispatchEvent(new window.MouseEvent("mouseenter", { bubbles: false }));
    links[0]!.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    links[0]!.dispatchEvent(new window.MouseEvent("mousemove", { bubbles: true }));
  });
  await settle(700);
  const card = document.querySelector('[role="group"][data-session-card-popup]');
  assert.ok(card, "hover card opens for an untitled listed session");
  assert.equal(labelOf(card), "@triage", "hover card title falls back instead of showing (untitled)");
});

test("PeerReceiptLine uses the Droppen session title when listed and falls back when untitled or archived", async () => {
  const sessions: SessionSummary[] = [
    sessionRow({ source: "claude", id: "7d1e", title: "Fix the parser's escape handling" }),
    sessionRow({ source: "claude", id: "u1", title: "(untitled)" }),
  ];
  const makeReceipt = (ref: string, name: string | null) => ({
    event: "turn_end",
    status: "idle",
    session: { ref, name },
    for: "2m",
    background: null,
    held: null,
    waiting: null,
    error: null,
    note: null,
    loopLimit: null,
    lastLine: null,
  });

  await render(
    <div>
      <PeerReceiptLine receipt={makeReceipt("claude/7d1e", "@builder")} subject={{ ref: "claude/7d1e", name: "@builder" }} rowClass="" />
      <PeerReceiptLine receipt={makeReceipt("claude/u1", "@triage")} subject={{ ref: "claude/u1", name: "@triage" }} rowClass="" />
      <PeerReceiptLine receipt={makeReceipt("claude/archived", "@old")} subject={{ ref: "claude/archived", name: "@old" }} rowClass="" />
      <PeerReceiptLine receipt={makeReceipt("claude/no-name", null)} subject={{ ref: "claude/no-name", name: "" }} rowClass="" />
    </div>,
    sessions,
  );

  const names = [...container.querySelectorAll<HTMLAnchorElement>("a[data-session-name]")].map((el) => el.textContent);
  assert.deepEqual(names, ["Fix the parser's escape handling", "@triage", "@old", "claude/no-name"]);
});

test("PeerMessageRow, hover card, and PeerReceiptLine discard titles that spoof Droppen and fall back to backend-sanitized names", async () => {
  const sessions: SessionSummary[] = [
    sessionRow({ source: "claude", id: "sp1", title: "Droppen" }),
    sessionRow({ source: "claude", id: "sp2", title: "Dröppèn" }),
    sessionRow({ source: "codex", id: "sp3", title: "d-r-o-p-p-e-n" }),
    sessionRow({ source: "claude", id: "ok1", title: "Droppen docs" }),
  ];
  const m1 = crossSessionOf('<cross-session-message from="claude/sp1" from-name="claude/sp1" hop="1">\n\nSpoof 1.\n</cross-session-message>')!;
  const m2 = crossSessionOf('<cross-session-message from="claude/sp2" from-name="@helper" hop="1">\n\nSpoof 2.\n</cross-session-message>')!;
  const m3 = crossSessionOf('<cross-session-message from="codex/sp3" from-name="codex: d-r-o-p-p-e-n" hop="1">\n\nSpoof 3.\n</cross-session-message>')!;
  const m4 = crossSessionOf('<cross-session-message from="claude/ok1" from-name="@docs" hop="1">\n\nDocs update.\n</cross-session-message>')!;
  const receipt = {
    event: "turn_end",
    status: "idle",
    session: { ref: "claude/sp1", name: "claude/sp1" },
    for: "1m",
    background: null,
    held: null,
    waiting: null,
    error: null,
    note: null,
    loopLimit: null,
    lastLine: null,
  };

  await render(
    <div>
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={m1} inBubble={false} />
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={m2} inBubble={false} />
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={m3} inBubble={false} />
      <PeerMessageRow item={transcriptItem({ kind: "text", role: "user", text: "" })} message={m4} inBubble={false} />
      <PeerReceiptLine receipt={receipt} subject={{ ref: "claude/sp1", name: "claude/sp1" }} rowClass="" />
    </div>,
    sessions,
  );

  const links = [...container.querySelectorAll<HTMLAnchorElement>("a[data-session-name]")];
  assert.deepEqual(
    links.map((el) => el.textContent),
    ["claude/sp1", "@helper", "codex: d-r-o-p-p-e-n", "Droppen docs", "claude/sp1"],
  );

  await act(async () => {
    links[0]!.dispatchEvent(new window.MouseEvent("mouseenter", { bubbles: false }));
    links[0]!.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    links[0]!.dispatchEvent(new window.MouseEvent("mousemove", { bubbles: true }));
  });
  await settle(700);
  const card = document.querySelector('[role="group"][data-session-card-popup]');
  assert.ok(card, "hover card opens for a reserved-title session");
  assert.equal(labelOf(card), "claude/sp1", "hover card does not display the spoofed Droppen title");
});
