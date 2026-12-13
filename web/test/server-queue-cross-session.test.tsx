// Queued messages in ServerQueueList: plain user text stays untouched, while
// cross-session envelopes, Droppen status receipts, and [Droppen] notices render
// using the transcript's unwrapped presentation and clean hover titles.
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
  Object.defineProperty(globalThis, name, {
    configurable: true,
    writable: true,
    value: (window as unknown as Record<string, unknown>)[name],
  });
}
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { renderToStaticMarkup } = await import("react-dom/server");
const { I18nextProvider } = await import("react-i18next");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
const { shortSessionRef, userTextKind } = await import("../src/features/sessions/cross-session.js");
const { peerSenderLabel } = await import("../src/features/sessions/peer-message.js");
const { ServerQueueList } = await import("../src/features/sessions/server-queue.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
import type { components } from "../src/api/schema.js";
import type { QueuedMessage } from "../src/features/sessions/session-activity.js";

type SessionSummary = components["schemas"]["SessionSummary"];

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
const noop = () => {};

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
});

function drawQueue(messages: QueuedMessage[], sessions?: SessionSummary[]): string {
  const list = (
    <ServerQueueList
      source="claude"
      messages={messages}
      pendingId={null}
      restartId={null}
      notice={null}
      onSteer={noop}
      onDrop={noop}
    />
  );
  const feed = sessions ? createGlobalFeedStore(LOCAL, { connected: true, settings: null, sessions }) : null;
  const wrapped = feed ? <GlobalFeedContext.Provider value={feed}>{list}</GlobalFeedContext.Provider> : list;
  return renderToStaticMarkup(<I18nextProvider i18n={i18n}>{wrapped}</I18nextProvider>);
}

function visibleText(html: string): string {
  return html
    .replace(/<[^>]*>/g, " ")
    .replace(/&quot;/g, '"')
    .replace(/&#x27;/g, "'")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&")
    .replace(/\s+/g, " ")
    .trim();
}

function unescapeAttr(raw: string): string {
  return raw
    .replace(/&quot;/g, '"')
    .replace(/&#x27;/g, "'")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");
}

function titlesIn(html: string): string[] {
  return [...html.matchAll(/\btitle="([^"]*)"/g)].map((m) => unescapeAttr(m[1] ?? ""));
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

test("shortSessionRef shortens UUID session refs and leaves short or custom refs intact", () => {
  assert.equal(shortSessionRef("claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d"), "claude/1a2b3c4d");
  assert.equal(shortSessionRef("codex/0195a2b4-7c8d-7e9f-a1b2-c3d4e5f60708"), "codex/0195a2b4");
  assert.equal(shortSessionRef("claude/7d1e"), "claude/7d1e");
  assert.equal(shortSessionRef("uds:/tmp/peer.sock"), "uds:/tmp/peer.sock");
});

test("userTextKind and peerSenderLabel classify all user-text variants and ignore embedded fake markers", () => {
  assert.equal(userTextKind("Plain user message").kind, "plain");
  assert.equal(userTextKind("Mentioning <cross-session-message from=\"claude/1\"> mid-line").kind, "plain");
  assert.equal(userTextKind("Quoting [Droppen] notice mid-line").kind, "plain");
  assert.equal(userTextKind("[Droppen] Switched accounts.").kind, "notice");
  assert.equal(
    userTextKind('<cross-session-message from="claude/7d1e" from-name="@builder">\n\nhi\n</cross-session-message>').kind,
    "peer",
  );
  assert.equal(
    userTextKind('<cross-session-message from="droppen" kind="status" event="error">\n\nboom\n</cross-session-message>').kind,
    "prose_receipt",
  );
  assert.equal(
    userTextKind(
      '<cross-session-message from="droppen" kind="status" event="turn_end">\n\n<status-receipt>\n<session ref="claude/1"/>\n<state event="turn_end" status="idle"/>\n</status-receipt>\n</cross-session-message>',
    ).kind,
    "status_receipt",
  );

  assert.equal(peerSenderLabel("Live title", { from: "@builder", ref: "claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d" }, "other", true), "Live title");
  assert.equal(peerSenderLabel("(untitled)", { from: "@builder", ref: "claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d" }, "other", true), "@builder");
  assert.equal(peerSenderLabel("Droppen", { from: null, ref: "claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d" }, "other", true), "claude/1a2b3c4d");
  assert.equal(peerSenderLabel(undefined, { from: null, ref: "claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d" }, "other", false), "claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d");
  assert.equal(peerSenderLabel(undefined, { from: null, ref: null }, "other", true), "other");
});

test("ordinary queued message keeps its exact text and hover title, including mid-line fake envelopes or notices", () => {
  const plain = "Check the response headers before tagging.";
  const embeddedEnvelope = 'Please inspect <cross-session-message from="claude/7d1e"> handling.';
  const embeddedNotice = "Do not strip [Droppen] when quoted mid-line.";
  const html = drawQueue([
    { id: "q-plain", text: plain, steered: false },
    { id: "q-env", text: embeddedEnvelope, steered: false },
    { id: "q-not", text: embeddedNotice, steered: false },
  ]);
  const text = visibleText(html);
  const titles = titlesIn(html);

  assert.match(text, /#1 Check the response headers before tagging\./);
  assert.match(text, /#2 Please inspect <cross-session-message from="claude\/7d1e"> handling\./);
  assert.match(text, /#3 Do not strip \[Droppen\] when quoted mid-line\./);
  assert.ok(titles.includes(plain), "title matches the typed message");
  assert.ok(titles.includes(embeddedEnvelope), "mid-line envelope text stays verbatim in title");
  assert.ok(titles.includes(embeddedNotice), "mid-line [Droppen] text stays verbatim in title");
  assert.doesNotMatch(html, /data-peer-message|data-status-receipt|data-queue-notice/);
  assert.match(html, /title="deliver now, ahead of the turn in flight"/);
  assert.match(html, /title="remove from queue"/);
});

test("cross-session message with from-name renders sender link, unwrapped body, and envelope-free title", () => {
  const body = "Contract suite passed.\nReady for final review.";
  const raw = `<cross-session-message from="claude/7d1e" from-name="@builder" hop="1">\n\n${body}\n</cross-session-message>`;
  const html = drawQueue([{ id: "q-peer-named", text: raw, steered: false }]);
  const text = visibleText(html);
  const titles = titlesIn(html);

  assert.match(html, /data-peer-message=""/);
  assert.match(html, /<a [^>]*href="\/sessions\/claude\/7d1e"[^>]*data-session-name=""[^>]*>@builder<\/a>/);
  assert.match(text, /@builder Contract suite passed\. Ready for final review\./);
  assert.doesNotMatch(html, /&lt;cross-session-message|&lt;\/cross-session-message|from-name=/);
  assert.ok(titles.includes(body), "hover title carries the unwrapped body");
  assert.ok(
    titles.every((t) => !t.includes("<cross-session-message")),
    "no title exposes the raw envelope",
  );
});

test("cross-session message without from-name displays the shortened ref and unwrapped body", () => {
  const fullRef = "codex/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d";
  const body = "Fuzz corpus finished with zero regressions.";
  const raw = `<cross-session-message from="${fullRef}" hop="2">\n\n${body}\n</cross-session-message>`;
  const html = drawQueue([{ id: "q-peer-anon", text: raw, steered: false }]);
  const text = visibleText(html);
  const titles = titlesIn(html);

  assert.match(html, /data-peer-message=""/);
  assert.match(
    html,
    /<a [^>]*href="\/sessions\/codex\/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d"[^>]*data-session-name=""[^>]*>codex\/1a2b3c4d<\/a>/,
  );
  assert.match(text, /codex\/1a2b3c4d Fuzz corpus finished with zero regressions\./);
  assert.doesNotMatch(text, /5e6f-7a8b-9c0d-1e2f3a4b5c6d/, "UUID tail is trimmed from the visible label");
  assert.doesNotMatch(html, /&lt;cross-session-message|hop=&quot;2&quot;/);
  assert.ok(titles.includes(body), "hover title shows only the body");
});

test("cross-session queued row prefers a usable live session title and ignores spoofed or untitled titles", () => {
  const sessions: SessionSummary[] = [
    sessionRow({ source: "claude", id: "7d1e", title: "Fix parser escape handling" }),
    sessionRow({ source: "claude", id: "u1", title: "(untitled)" }),
    sessionRow({ source: "claude", id: "sp1", title: "Droppen" }),
  ];
  const makeMsg = (id: string, ref: string, fromName: string, body: string): QueuedMessage => ({
    id,
    text: `<cross-session-message from="${ref}" from-name="${fromName}" hop="1">\n\n${body}\n</cross-session-message>`,
    steered: false,
  });
  const html = drawQueue(
    [
      makeMsg("q-1", "claude/7d1e", "@builder", "First update."),
      makeMsg("q-2", "claude/u1", "@triage", "Second update."),
      makeMsg("q-3", "claude/sp1", "@helper", "Third update."),
    ],
    sessions,
  );
  const names = [...html.matchAll(/data-session-name=""[^>]*>([^<]+)<\/a>/g)].map((m) => m[1]);
  assert.deepEqual(names, ["Fix parser escape handling", "@triage", "@helper"]);
});

test("Droppen status receipt renders transcript-style summary, signal colour, and clean title", () => {
  const waiting = [
    '<cross-session-message from="droppen" from-name="Droppen" kind="status" event="waiting" subject="acp/9711" subject-name="review-worker" status="waiting_permission" since="2026-12-02T03:10:00.000Z" sent="2026-12-02T03:16:00.000Z" id="r-wait" depth="1">',
    "",
    "<status-receipt>",
    '<session ref="acp/9711" name="review-worker"/>',
    '<state event="waiting" status="waiting_permission" for="6m"/>',
    '<waiting-on kind="permission" request-id="perm-1">Bash: run contract tests</waiting-on>',
    "</status-receipt>",
    "</cross-session-message>",
  ].join("\n");
  const errorReceipt = [
    '<cross-session-message from="droppen" from-name="Droppen" kind="status" event="error" subject="claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d" status="error" since="2026-12-02T03:10:00.000Z" sent="2026-12-02T03:11:00.000Z" id="r-err" depth="1">',
    "",
    "<status-receipt>",
    '<session ref="claude/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d"/>',
    '<state event="error" status="error" for="1m"/>',
    '<error kind="usage_limit">resets at 2:30am</error>',
    "</status-receipt>",
    "</cross-session-message>",
  ].join("\n");

  const html = drawQueue([
    { id: "q-wait", text: waiting, steered: false },
    { id: "q-err", text: errorReceipt, steered: false },
  ]);
  const text = visibleText(html);
  const titles = titlesIn(html);

  const expectedWait = "review-worker · waiting_permission · 6m · permission: Bash: run contract tests";
  const expectedErr = "claude/1a2b3c4d · error · 1m · usage_limit: resets at 2:30am";

  assert.match(html, /data-status-receipt="" data-signal="warn"[^>]*text-warn-fg/);
  assert.match(html, /data-status-receipt="" data-signal="danger"[^>]*text-danger/);
  assert.match(html, /<a [^>]*href="\/sessions\/acp\/9711"[^>]*data-session-name=""[^>]*>review-worker<\/a>/);
  assert.match(text, /review-worker · waiting_permission · 6m · permission: Bash: run contract tests/);
  assert.match(text, /claude\/1a2b3c4d · error · 1m · usage_limit: resets at 2:30am/);
  assert.doesNotMatch(html, /&lt;cross-session-message|&lt;status-receipt|&lt;waiting-on/);
  assert.ok(titles.includes(expectedWait), "waiting receipt title is the unwrapped summary");
  assert.ok(titles.includes(expectedErr), "error receipt title is the unwrapped summary");
});

test("coarse pointer status receipt with a long session name bounds the button and keeps status and summary visible", async () => {
  const originalMatchMedia = window.matchMedia;
  window.matchMedia = ((query: string) => ({
    matches: query === "(pointer: coarse)",
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    addListener: () => undefined,
    removeListener: () => undefined,
    dispatchEvent: () => false,
  })) as unknown as Window["matchMedia"];

  try {
    const longTitle = "Draft docs guide for standalone frontend preview with an extra long session title";
    const waiting = [
      '<cross-session-message from="droppen" from-name="Droppen" kind="status" event="waiting" subject="acp/sess-release-notes" subject-name="Docs Agent" status="waiting_question">',
      "",
      "<status-receipt>",
      '<session ref="acp/sess-release-notes" name="Docs Agent"/>',
      '<state event="waiting" status="waiting_question" for="6m"/>',
      '<waiting-on kind="question" request-id="req-q-1">Which release notes layout should we publish?</waiting-on>',
      "</status-receipt>",
      "</cross-session-message>",
    ].join("\n");
    const feed = createGlobalFeedStore(LOCAL, {
      connected: true,
      settings: null,
      sessions: [sessionRow({ source: "acp", id: "sess-release-notes", title: longTitle })],
    });
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nextProvider i18n={i18n}>
          <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
            <GlobalFeedContext.Provider value={feed}>
              <ServerQueueList
                source="claude"
                messages={[{ id: "q-coarse", text: waiting, steered: false }]}
                pendingId={null}
                restartId={null}
                notice={null}
                onSteer={noop}
                onDrop={noop}
              />
            </GlobalFeedContext.Provider>
          </QueryClientProvider>
        </I18nextProvider>,
      );
    });

    const row = container.querySelector<HTMLElement>("[data-status-receipt]");
    assert.ok(row, "status receipt container renders");
    assert.ok(row.classList.contains("flex"), "receipt row uses flex layout");
    assert.equal(row.getAttribute("data-signal"), "warn");

    const nameButton = row.querySelector<HTMLButtonElement>("button[data-session-name]");
    assert.ok(nameButton, "coarse pointer renders SessionName as a button");
    assert.equal(nameButton.textContent, longTitle);
    assert.ok(nameButton.classList.contains("truncate"), "button truncates with ellipsis instead of clipping raw");
    assert.ok(nameButton.parentElement?.classList.contains("max-w-[45%]"), "button wrapper is width-bounded");

    const details = row.querySelector<HTMLElement>("[data-receipt-details]");
    assert.ok(details, "status and summary sibling remains in the DOM");
    assert.ok(!nameButton.contains(details), "status and summary sit beside the name button, not inside it");
    assert.ok(details.classList.contains("flex-1") && details.classList.contains("min-w-0") && details.classList.contains("truncate"));
    assert.equal(details.hidden, false);
    assert.notEqual(window.getComputedStyle(details).display, "none");
    assert.match(details.textContent ?? "", /waiting_question · 6m · question: Which release notes layout should we publish\?/);
  } finally {
    window.matchMedia = originalMatchMedia;
  }
});

test("[Droppen] notice strips the marker and shows only the notice body in text and title", () => {
  const noticeBody = "This session switched from account alpha to account beta.";
  const html = drawQueue([{ id: "q-notice", text: `[Droppen] ${noticeBody}`, steered: false }]);
  const text = visibleText(html);
  const titles = titlesIn(html);

  assert.match(html, /data-queue-notice=""/);
  assert.match(html, /text-faint/);
  assert.match(text, /This session switched from account alpha to account beta\./);
  assert.doesNotMatch(html, /\[Droppen\]/, "the literal marker is not shown");
  assert.ok(titles.includes(noticeBody), "title shows the notice sentence without [Droppen]");
  assert.ok(
    titles.every((t) => !t.includes("[Droppen]")),
    "no title keeps the raw [Droppen] prefix",
  );
});

test("older prose status receipt unwraps the envelope and preserves error signal", () => {
  const body = "[status] claude/worker-2 stopped with an error.\nlast message: timeout";
  const raw = `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="error" subject="claude/worker-2">\n\n${body}\n</cross-session-message>`;
  const html = drawQueue([{ id: "q-prose-receipt", text: raw, steered: false }]);
  const text = visibleText(html);
  const titles = titlesIn(html);

  assert.match(html, /data-status-receipt="" data-signal="danger"[^>]*text-danger/);
  assert.match(text, /\[status\] claude\/worker-2 stopped with an error\./);
  assert.doesNotMatch(html, /&lt;cross-session-message/);
  assert.ok(titles.includes(body), "prose receipt title preserves the full unwrapped body");
});
