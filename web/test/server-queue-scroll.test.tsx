// ServerQueueList and OutboxList height cap, internal scroll container,
// sticky header, scroll-cue state, and ReceiptBadge signal markers.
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
const { QUEUE_LIST_SCROLLER_CLASS } = await import("../src/features/sessions/queue-scroll.js");
import type { QueuedMessage } from "../src/features/sessions/session-activity.js";
import type { OutgoingMessage } from "../src/features/sessions/send-receipts.js";

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
const noop = () => {};

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  container.innerHTML = "";
});

function makeMessages(count: number): QueuedMessage[] {
  return Array.from({ length: count }, (_, i) => ({
    id: `q-${i + 1}`,
    text: `Message ${i + 1}: draft note about layout`,
    steered: false,
  }));
}

async function mount(node: React.ReactElement) {
  root = createRoot(container);
  await act(async () => {
    root?.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>);
  });
}

test("ServerQueueList applies height cap, internal scroll, sticky header, and direct data-queue-row children for 2 and 28 items", async () => {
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
    assert.ok(scroller.className.includes("max-h-[min(12rem,25dvh)]"), "caps height with viewport-aware ceiling");
    assert.ok(scroller.className.includes("overflow-y-auto"), "scrolls vertically inside");
    assert.ok(scroller.className.includes("overscroll-contain"), "prevents scroll chaining");
    assert.ok(scroller.className.includes("scroll-pt-7"), "offsets focus/scroll targets clear of sticky header");
    assert.equal(scroller.className, QUEUE_LIST_SCROLLER_CLASS);

    const header = scroller.querySelector<HTMLElement>("[data-server-queue-header]");
    assert.ok(header, "renders sticky header");
    assert.ok(header.className.includes("sticky") && header.className.includes("top-0"), "header stays pinned at top");
    assert.match(header.textContent ?? "", new RegExp(`queued in the session \\(${count}\\)`));

    const directRows = scroller.querySelectorAll(":scope > [data-queue-row]");
    assert.equal(directRows.length, count, `preserves ${count} direct :scope > [data-queue-row] children`);
    await act(async () => root?.unmount());
    root = null;
  }
});

test("ServerQueueList toggles scroll cues as the list scrolls from top to middle to bottom", async () => {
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

  let scrollTop = 0;
  Object.defineProperties(scroller, {
    clientHeight: { configurable: true, get: () => 192 },
    scrollHeight: { configurable: true, get: () => 808 },
    scrollTop: {
      configurable: true,
      get: () => scrollTop,
      set: (v: number) => {
        scrollTop = v;
      },
    },
  });

  // Trigger scroll recalculation at top (scrollTop = 0): bottom fade visible, header divider transparent.
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.ok(container.querySelector("[data-server-queue-fade]"), "shows bottom fade while more rows sit below");
  assert.ok(
    scroller.querySelector("[data-server-queue-header]")?.className.includes("border-transparent"),
    "no header divider at scrollTop=0",
  );

  // Mid-scroll: header hairline divider appears, bottom fade stays visible.
  scrollTop = 300;
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.ok(container.querySelector("[data-server-queue-fade]"), "keeps bottom fade mid-scroll");
  assert.ok(
    scroller.querySelector("[data-server-queue-header]")?.className.includes("border-border"),
    "shows header hairline divider when scrolled down",
  );

  // Scrolled to bottom: bottom fade clears, last and first drop buttons work.
  scrollTop = 616;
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

test("OutboxList applies the same height cap, internal scroll, and sticky header", async () => {
  const queue: OutgoingMessage[] = Array.from({ length: 12 }, (_, i) => ({
    clientMessageId: `c-${i + 1}`,
    text: `Queued draft ${i + 1}`,
  }));
  await mount(
    <OutboxList
      queue={queue}
      paused={false}
      steering={false}
      headAction="send"
      checking={false}
      onSendHead={noop}
      onSteerHead={noop}
      onResend={noop}
      onCheck={noop}
      onRemove={noop}
    />,
  );
  const scroller = container.querySelector<HTMLElement>("[data-outbox-list]");
  assert.ok(scroller, "renders [data-outbox-list]");
  assert.equal(scroller.className, QUEUE_LIST_SCROLLER_CLASS);
  const header = scroller.querySelector<HTMLElement>("[data-outbox-header]");
  assert.ok(header?.className.includes("sticky") && header.className.includes("top-0"), "outbox header is sticky");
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
