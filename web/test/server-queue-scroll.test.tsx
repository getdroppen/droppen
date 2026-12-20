// ServerQueueList and OutboxList height cap, internal scroll container,
// sticky header/bottom notice spacing, child-resize scroll-cue observation,
// and ReceiptBadge signal markers.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";

const { window, document, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { renderToStaticMarkup } = await import("react-dom/server");
const { I18nextProvider } = await import("react-i18next");
const { ServerQueueList } = await import("../src/features/sessions/server-queue.js");
const { OutboxList } = await import("../src/features/sessions/outbox-list.js");
const { ReceiptBadge } = await import("../src/features/sessions/receipt-badge.js");
const { QUEUE_LIST_HEADER_CLASS, QUEUE_LIST_SCROLLER_CLASS } = await import("../src/features/sessions/queue-scroll.js");
import type { QueuedMessage } from "../src/features/sessions/session-activity.js";
import type { OutgoingMessage } from "../src/features/sessions/send-receipts.js";

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
const noop = () => {};

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
const originalResizeObserver = globalThis.ResizeObserver;

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  container.innerHTML = "";
  globalThis.ResizeObserver = originalResizeObserver;
});

function makeMessages(count: number): QueuedMessage[] {
  return Array.from({ length: count }, (_, i) => ({
    id: `q-${i + 1}`,
    text: `Message ${i + 1}: draft note about layout`,
    steered: false,
  }));
}

function makeOutbox(count: number): OutgoingMessage[] {
  return Array.from({ length: count }, (_, i) => ({
    clientMessageId: `c-${i + 1}`,
    text: `Queued draft ${i + 1}`,
  }));
}

async function mount(node: React.ReactElement) {
  root = createRoot(container);
  await act(async () => {
    root?.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>);
  });
}

function stubScrollMetrics(el: HTMLDivElement, metrics: { clientHeight: number; scrollHeight: number; scrollTop: number }) {
  Object.defineProperties(el, {
    clientHeight: { configurable: true, get: () => metrics.clientHeight },
    scrollHeight: { configurable: true, get: () => metrics.scrollHeight },
    scrollTop: {
      configurable: true,
      get: () => metrics.scrollTop,
      set: (v: number) => {
        metrics.scrollTop = v;
      },
    },
  });
}

test("ServerQueueList applies pane-relative height cap, single-source queue-scroll utility, sticky header, and direct data-queue-row children for 2 and 28 items", async () => {
  for (const count of [2, 28]) {
    await mount(
      <ServerQueueList
        source="claude"
        messages={makeMessages(count)}
        pendingId={null}
        restartId={null}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-server-queue]");
    assert.ok(scroller, "renders [data-server-queue]");
    assert.equal(scroller.className, QUEUE_LIST_SCROLLER_CLASS);
    assert.ok(scroller.className.includes("queue-scroll"), "uses shared queue-scroll utility");
    assert.ok(scroller.className.includes("max-h-[min(12rem,20cqh)]"), "caps height against pane cqh ceiling");
    assert.ok(scroller.className.includes("scroll-pt-7"), "offsets focus/scroll targets clear of sticky header");
    assert.ok(
      !scroller.className.includes("overflow-y-auto") && !scroller.className.includes("overscroll-contain"),
      "does not duplicate overflow/overscroll classes already defined by @utility queue-scroll",
    );

    const header = scroller.querySelector<HTMLElement>("[data-server-queue-header]");
    assert.ok(header, "renders sticky header");
    assert.ok(header.className.startsWith(QUEUE_LIST_HEADER_CLASS), "uses shared sticky header class");
    assert.match(header.textContent ?? "", new RegExp(`queued in the session \\(${count}\\)`));

    const directRows = scroller.querySelectorAll(":scope > [data-queue-row]");
    assert.equal(directRows.length, count, `preserves ${count} direct :scope > [data-queue-row] children`);
    await act(async () => root?.unmount());
    root = null;
  }
});

test("ServerQueueList toggles pointer-events-none scroll cues across top/mid/bottom and resets cleanly when emptied", async () => {
  const dropped: string[] = [];
  await mount(
    <ServerQueueList
      source="claude"
      messages={makeMessages(28)}
      pendingId={null}
      restartId={null}
      notice={null}
      onSteer={noop}
      onDrop={(qid) => dropped.push(qid)}
    />,
  );
  const scroller = container.querySelector<HTMLDivElement>("[data-server-queue]");
  assert.ok(scroller);

  const metrics = { clientHeight: 192, scrollHeight: 808, scrollTop: 0 };
  stubScrollMetrics(scroller, metrics);

  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  const fade = container.querySelector<HTMLElement>("[data-server-queue-fade]");
  assert.ok(fade, "shows bottom fade while more rows sit below");
  assert.ok(fade.className.includes("pointer-events-none"), "bottom fade never intercepts pointer clicks");
  assert.ok(
    scroller.querySelector("[data-server-queue-header]")?.className.includes("border-transparent"),
    "no header divider at scrollTop=0",
  );

  metrics.scrollTop = 300;
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.ok(container.querySelector("[data-server-queue-fade]"), "keeps bottom fade mid-scroll");
  assert.ok(
    scroller.querySelector("[data-server-queue-header]")?.className.includes("border-border"),
    "shows header hairline divider when scrolled down",
  );

  metrics.scrollTop = 616;
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.equal(container.querySelector("[data-server-queue-fade]"), null, "clears bottom fade at scroll bottom");

  const rows = scroller.querySelectorAll<HTMLElement>(":scope > [data-queue-row]");
  assert.equal(rows.length, 28);
  const lastDrop = rows[27]?.querySelector<HTMLButtonElement>('button[title="remove from queue"]');
  const firstDrop = rows[0]?.querySelector<HTMLButtonElement>('button[title="remove from queue"]');
  assert.ok(lastDrop && firstDrop);
  await act(async () => {
    lastDrop.click();
    firstDrop.click();
  });
  assert.deepEqual(dropped, ["q-28", "q-1"]);

  // Emptying the queue clears any held scroll cue cleanly before a shorter list mounts.
  await act(async () => {
    root?.render(
      <I18nextProvider i18n={i18n}>
        <ServerQueueList
          source="claude"
          messages={[]}
          pendingId={null}
          restartId={null}
          notice={null}
          onSteer={noop}
          onDrop={noop}
        />
      </I18nextProvider>,
    );
  });
  assert.equal(container.querySelector("[data-server-queue]"), null);
  await act(async () => {
    root?.render(
      <I18nextProvider i18n={i18n}>
        <ServerQueueList
          source="claude"
          messages={makeMessages(2)}
          pendingId={null}
          restartId={null}
          notice={null}
          onSteer={noop}
          onDrop={noop}
        />
      </I18nextProvider>,
    );
  });
  assert.equal(container.querySelector("[data-server-queue-fade]"), null);
  assert.ok(
    container.querySelector("[data-server-queue-header]")?.className.includes("border-transparent"),
    "header divider resets cleanly after queue empties",
  );
});

test("ServerQueueList refreshes scroll cues when a child row grows inside a capped container without item count or scroll changes", async () => {
  const callbacks: ResizeObserverCallback[] = [];
  const observedTargets: Element[] = [];
  class FakeResizeObserver {
    private cb: ResizeObserverCallback;
    constructor(cb: ResizeObserverCallback) {
      this.cb = cb;
      callbacks.push(cb);
    }
    observe(target: Element) {
      observedTargets.push(target);
    }
    unobserve() {}
    disconnect() {}
  }
  globalThis.ResizeObserver = FakeResizeObserver as unknown as typeof ResizeObserver;

  await mount(
    <ServerQueueList
      source="claude"
      messages={makeMessages(5)}
      pendingId={null}
      restartId={null}
      notice={null}
      onSteer={noop}
      onDrop={noop}
    />,
  );
  const scroller = container.querySelector<HTMLDivElement>("[data-server-queue]");
  assert.ok(scroller);
  const rows = scroller.querySelectorAll<HTMLElement>(":scope > [data-queue-row]");
  assert.equal(rows.length, 5);
  assert.ok(observedTargets.includes(scroller), "observes scroll container");
  assert.ok(observedTargets.includes(rows[0]!), "observes direct child rows");

  const metrics = { clientHeight: 192, scrollHeight: 165, scrollTop: 0 };
  stubScrollMetrics(scroller, metrics);
  await act(async () => {
    for (const cb of callbacks) cb([], {} as ResizeObserver);
  });
  assert.equal(container.querySelector("[data-server-queue-fade]"), null, "no fade before child grows");

  // Simulate parkedReason / restarting copy expanding row #1 past the 192px cap with identical item count.
  metrics.scrollHeight = 248;
  await act(async () => {
    for (const cb of callbacks) cb([], {} as ResizeObserver);
  });
  assert.ok(container.querySelector("[data-server-queue-fade]"), "bottom fade appears immediately when child height grows");
});

test("ServerQueueList adds scroll-pb-8 and suppresses fade while sticky bottom notice is shown", async () => {
  await mount(
    <ServerQueueList
      source="claude"
      messages={makeMessages(12)}
      pendingId={null}
      restartId={null}
      notice={{ tone: "info", qid: "q-1", text: "delivered — it runs next" }}
      onSteer={noop}
      onDrop={noop}
    />,
  );
  const scroller = container.querySelector<HTMLDivElement>("[data-server-queue]");
  assert.ok(scroller);
  const metrics = { clientHeight: 192, scrollHeight: 420, scrollTop: 0 };
  stubScrollMetrics(scroller, metrics);
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  assert.ok(scroller.className.includes("scroll-pb-8"), "reserves bottom scroll padding for sticky notice");
  const banner = scroller.querySelector<HTMLElement>('[data-queue-notice-banner="info"]');
  assert.ok(banner, "renders bottom notice inside [data-server-queue]");
  assert.ok(banner.className.includes("sticky") && banner.className.includes("bottom-0"), "bottom notice stays sticky");
  assert.ok(banner.className.includes("border-border"), "shows top hairline divider while rows lie below");
  assert.equal(container.querySelector("[data-server-queue-fade]"), null, "omits fade when sticky bottom notice is present");

  // Scrolling to bottom clears the top hairline without removing scroll-pb-8.
  metrics.scrollTop = 228;
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.ok(banner.className.includes("border-transparent"), "clears notice top divider at scroll bottom");

  // Removing notice clears scroll-pb-8.
  await act(async () => {
    root?.render(
      <I18nextProvider i18n={i18n}>
        <ServerQueueList
          source="claude"
          messages={makeMessages(12)}
          pendingId={null}
          restartId={null}
          notice={null}
          onSteer={noop}
          onDrop={noop}
        />
      </I18nextProvider>,
    );
  });
  assert.ok(!scroller.className.includes("scroll-pb-8"), "clears scroll-pb-8 when bottom notice is absent");
});

test("OutboxList keeps sticky header single-line, places warnings below header, and toggles scroll cues", async () => {
  const removed: string[] = [];
  await mount(
    <OutboxList
      queue={makeOutbox(2)}
      paused={false}
      steering={false}
      headAction="send"
      checking={false}
      onSendHead={noop}
      onSteerHead={noop}
      onResend={noop}
      onCheck={noop}
      onRemove={(m) => removed.push(m.clientMessageId)}
    />,
  );
  const compactScroller = container.querySelector<HTMLDivElement>("[data-outbox-list]");
  assert.ok(compactScroller, "renders [data-outbox-list]");
  assert.equal(compactScroller.className, QUEUE_LIST_SCROLLER_CLASS);
  assert.equal(compactScroller.querySelectorAll(":scope > [data-outbox-row]").length, 2);
  assert.equal(container.querySelector("[data-outbox-fade]"), null, "no fade for compact 2-item outbox");

  // Rerender with 12 items + paused + unknown head + steering warnings.
  const longQueue: OutgoingMessage[] = [{ clientMessageId: "c-1", text: "Unknown head", state: "unknown" }, ...makeOutbox(11).slice(1)];
  await act(async () => {
    root?.render(
      <I18nextProvider i18n={i18n}>
        <OutboxList
          queue={longQueue}
          paused
          steering
          headAction="send"
          checking={false}
          onSendHead={noop}
          onSteerHead={noop}
          onResend={noop}
          onCheck={noop}
          onRemove={(m) => removed.push(m.clientMessageId)}
        />
      </I18nextProvider>,
    );
  });

  const scroller = container.querySelector<HTMLDivElement>("[data-outbox-list]");
  assert.ok(scroller);
  const header = scroller.querySelector<HTMLElement>("[data-outbox-header]");
  assert.ok(header, "renders sticky outbox header");
  assert.ok(header.className.startsWith(QUEUE_LIST_HEADER_CLASS), "reuses shared QUEUE_LIST_HEADER_CLASS");
  assert.equal(header.textContent?.trim(), "waiting to send (11)");

  const warnings = scroller.querySelectorAll<HTMLElement>(":scope > [data-outbox-warning]");
  assert.equal(warnings.length, 3, "paused, unknown, and steering warnings render as non-sticky sibling rows below header");
  for (const w of warnings) {
    assert.ok(!w.className.includes("sticky"), "warning row is not sticky");
  }

  const metrics = { clientHeight: 192, scrollHeight: 460, scrollTop: 0 };
  stubScrollMetrics(scroller, metrics);
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  const fade = container.querySelector<HTMLElement>("[data-outbox-fade]");
  assert.ok(fade && fade.className.includes("pointer-events-none"), "shows pointer-events-none fade when overflowing");
  assert.ok(header.className.includes("border-transparent"));

  metrics.scrollTop = 120;
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.ok(header.className.includes("border-border"), "shows header divider when scrolled");
  assert.ok(container.querySelector("[data-outbox-fade]"), "keeps fade mid-scroll");

  metrics.scrollTop = 268;
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.equal(container.querySelector("[data-outbox-fade]"), null, "clears fade at scroll bottom");

  const rows = scroller.querySelectorAll<HTMLElement>(":scope > [data-outbox-row]");
  assert.equal(rows.length, 11);
  rows[10]?.querySelector<HTMLButtonElement>('button[title="remove from queue"]')?.click();
  assert.deepEqual(removed, ["c-11"]);
});

test("ReceiptBadge marks coloured delivery states with data-signal and leaves neutral states unmarked", () => {
  const render = (state: React.ComponentProps<typeof ReceiptBadge>["state"]) =>
    renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <ReceiptBadge state={state} />
      </I18nextProvider>,
    );
  assert.match(render("failed"), /data-signal="failed"/);
  assert.match(render("executed"), /data-signal="ok"/);
  assert.match(render("unknown"), /data-signal="warn"/);
  assert.match(render("unsent"), /data-signal="warn"/);
  assert.match(render("refused"), /data-signal="warn"/);
  assert.doesNotMatch(render("delivered"), /data-signal=/);
  assert.doesNotMatch(render("saved"), /data-signal=/);
  assert.doesNotMatch(render("sending"), /data-signal=/);
});
