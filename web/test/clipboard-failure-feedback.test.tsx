// Clipboard failure feedback across SessionRowMenu (sessions-layout.tsx) and
// AgentNameChip (session-meta.tsx): insecure HTTP contexts where
// `navigator.clipboard` is undefined and rejected writes never throw and
// surface a copy-failure notice with selectable full text.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest, flush } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true });

class SizingResizeObserver {
  constructor(private readonly cb: ResizeObserverCallback) {}
  observe(target: Element) {
    const h = (target as HTMLElement).className?.includes("overflow-y-auto") ? 500 : 53;
    const rect = { x: 0, y: 0, top: 0, left: 0, right: 320, bottom: h, width: 320, height: h, toJSON() {} } as DOMRectReadOnly;
    this.cb(
      [{ target, contentRect: rect, borderBoxSize: [{ blockSize: h, inlineSize: 320 }], contentBoxSize: [{ blockSize: h, inlineSize: 320 }], devicePixelContentBoxSize: [] } as unknown as ResizeObserverEntry],
      this as unknown as ResizeObserver,
    );
  }
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver = SizingResizeObserver;
(window as unknown as Record<string, unknown>).ResizeObserver = SizingResizeObserver;
for (const name of ["AbortController", "AbortSignal"]) {
  Object.defineProperty(globalThis, name, {
    configurable: true,
    writable: true,
    value: (window as unknown as Record<string, unknown>)[name],
  });
}

const { act } = await import("react");
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { AgentNameChip } = await import("../src/features/sessions/session-meta.js");
const { SessionsLayout } = await import("../src/features/sessions/sessions-layout.js");
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];

const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const setClipboard = (value: unknown) =>
  Object.defineProperty(window.navigator, "clipboard", { configurable: true, value });

test("AgentNameChip opens a selectable full-name popover when clipboard fails", async (t) => {
  const longName = "very-long-agent-session-name-that-truncates-on-mobile-390px";
  setClipboard(undefined);
  t.after(() => setClipboard(undefined));

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<AgentNameChip name={longName} />, { withRouter: false });
  });
  t.after(() => page.unmount());

  const chip = document.querySelector<HTMLButtonElement>("button[data-agent-name]")!;
  assert.ok(chip);

  await act(async () => {
    click(chip);
    await flush(30);
  });

  assert.equal(page.errors.length, 0);
  const fallback = document.querySelector<HTMLElement>("[data-copy-fallback]");
  assert.ok(fallback, "copy failure popover opens with selectable full name");
  assert.ok(fallback.textContent?.includes(longName), "full untruncated agent name is rendered");
  const selectable = fallback.querySelector<HTMLElement>(".select-all");
  assert.ok(selectable, "full agent name has select-all for manual selection");
  assert.equal(selectable.textContent, longName);
  assert.match(fallback.textContent ?? "", /cannot copy/);
});

test("SessionRowMenu reports copy failure via NoticeBar without throwing when clipboard is missing or rejects", async (t) => {
  harness.openLocalMachine({
    fetch: async () => Response.json({}),
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  });

  setClipboard(undefined);
  t.after(() => setClipboard(undefined));

  const session = {
    source: "claude",
    id: "sess-copy-fail-9999",
    title: "Deploy check",
    cwd: "/home/demo/app",
    filePath: "/tmp/s.jsonl",
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-12-01T00:00:00.000Z",
    updatedAt: "2026-12-01T00:10:00.000Z",
    sizeBytes: 1024,
    scope: "owned",
    status: "idle",
    activity: "idle",
    asking: false,
    resident: null,
    pinned: false,
    archived: false,
    agentName: "deploy-worker-alpha-long-name",
  } as unknown as SessionSummary;

  const feed = createGlobalFeedStore(LOCAL, { connected: true, settings: { homeDir: "/home/demo" } as never, sessions: [session] });

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <GlobalFeedContext.Provider value={feed}>
        <SessionsLayout />
      </GlobalFeedContext.Provider>,
      { initialEntries: ["/"] },
    );
  });
  t.after(() => page.unmount());

  await until("session row rendered", () => document.querySelector("[data-ctx-row]") !== null);
  const rowEl = document.querySelector<HTMLElement>("[data-ctx-row]")!;

  // 1. Insecure HTTP context (`navigator.clipboard === undefined`) -> copy session id
  await act(async () => {
    rowEl.dispatchEvent(new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 10 }));
    await flush(30);
  });
  const copyIdItem = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (el) => el.textContent === "copy session id",
  );
  assert.ok(copyIdItem, "copy session id menu item open");
  await act(async () => {
    click(copyIdItem);
    await flush(30);
  });
  assert.equal(page.errors.length, 0, "no uncaught TypeError when clipboard is undefined");
  await until("copy failure notice rendered for session id", () => document.querySelector("[data-copy-fallback]") !== null);
  assert.equal(document.querySelector("[data-copy-fallback]")!.textContent, "sess-copy-fail-9999");
  assert.equal(document.querySelector('[data-audit-row="notice-bar"]')?.getAttribute("role"), "status");

  // Non-copy notices keep NoticeBar without a live-region role attribute
  const { emitSessionNotice } = await import("../src/features/sessions/sessions-layout.js");
  await act(async () => {
    emitSessionNotice("archived (stopped child processes: worker-1)", "warn");
    await flush(20);
  });
  assert.equal(document.querySelector('[data-audit-row="notice-bar"]')?.getAttribute("role"), null);

  // 2. Rejected writeText -> copy agent name
  setClipboard({ writeText: () => Promise.reject(new Error("NotAllowedError")) });
  await act(async () => {
    rowEl.dispatchEvent(new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 10 }));
    await flush(30);
  });
  const copyNameItem = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (el) => el.textContent === "copy agent name",
  );
  assert.ok(copyNameItem, "copy agent name menu item open");
  await act(async () => {
    click(copyNameItem);
    await flush(30);
  });
  await until(
    "copy failure notice updated for agent name",
    () => document.querySelector("[data-copy-fallback]")?.textContent === "deploy-worker-alpha-long-name",
  );
});
