// Per-row hover and expand/collapse isolation inside a StepGroup with mixed
// thinking and tool rows (jsdom + react-dom/client).
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { PairingContext } = await import("../src/features/sessions/transcript-context.js");
const { pairToolResults } = await import("../src/features/sessions/transcript-groups.js");
const { StepGroup, stepRowKey } = await import("../src/features/sessions/transcript-rows.js");
const { transcriptItem: item } = await import("./session-fixtures.js");
const { makeI18n } = await import("./render.js");

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });

const MIXED_ITEMS = [
  item({
    kind: "thinking",
    text: "First thought: check workspace status before editing.",
    timestamp: "2026-11-15T10:00:00Z",
  }),
  item({
    kind: "tool_use",
    toolName: "Bash",
    toolUseId: "m-1",
    text: "Check status",
    detail: "git status --short",
    timestamp: "2026-11-15T10:00:01Z",
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "m-1",
    text: "M docs/release.md",
    timestamp: "2026-11-15T10:00:01.300Z",
  }),
  item({
    kind: "thinking",
    text: "Second thought: verify test targets before running the suite.",
    timestamp: "2026-11-15T10:00:02Z",
  }),
  item({
    kind: "tool_use",
    toolName: "Bash",
    toolUseId: "m-2",
    text: "Run unit tests",
    detail: "pnpm test",
    timestamp: "2026-11-15T10:00:03Z",
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "m-2",
    text: "12 tests passed",
    timestamp: "2026-11-15T10:00:04Z",
  }),
  item({
    kind: "thinking",
    text: "Third thought: summarize results cleanly for the user.",
    timestamp: "2026-11-15T10:00:05Z",
  }),
  item({
    kind: "tool_use",
    toolName: "Bash",
    toolUseId: "m-3",
    text: "Check diff stat",
    detail: "git diff --stat",
    timestamp: "2026-11-15T10:00:06Z",
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "m-3",
    text: "1 file changed, 4 insertions(+)",
    timestamp: "2026-11-15T10:00:06.400Z",
  }),
];

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

async function mountMixed(base = 0, live = false) {
  const pairing = pairToolResults(MIXED_ITEMS);
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <QueryClientProvider client={queryClient}>
          <PairingContext.Provider value={pairing}>
            <StepGroup items={MIXED_ITEMS} base={base} live={live} />
          </PairingContext.Provider>
        </QueryClientProvider>
      </I18nextProvider>,
    );
  });
}

async function toggleDetails(details: HTMLDetailsElement, open: boolean) {
  await act(async () => {
    details.open = open;
    details.dispatchEvent(new window.Event("toggle", { bubbles: false }));
  });
}

async function moveHover(from: HTMLElement | null, to: HTMLElement | null) {
  await act(async () => {
    if (from) {
      from.dispatchEvent(new window.MouseEvent("mouseout", { bubbles: true, relatedTarget: to }));
    }
    if (to) {
      to.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true, relatedTarget: from }));
    }
  });
}

function allStepSummaries(): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>("[data-step-row] > summary")];
}

function assertOnlyHovered(expected: HTMLElement, label: string) {
  const hovered = allStepSummaries().filter((s) => s.hasAttribute("data-hovered"));
  assert.equal(hovered.length, 1, `${label}: exactly one row should carry data-hovered`);
  assert.equal(hovered[0], expected, `${label}: hovered row must be the target row`);
  assert.ok(expected.className.includes("bg-hover"), `${label}: hovered row must have bg-hover`);
  for (const s of allStepSummaries()) {
    if (s !== expected) {
      assert.equal(s.hasAttribute("data-hovered"), false, `${label}: non-target row must not have data-hovered`);
      assert.equal(/\bbg-hover\b/.test(s.className.replace(/hover:bg-hover/g, "")), false, `${label}: non-target row must not carry active bg-hover`);
    }
  }
}

test("hovering and toggling thinking and tool rows stays strictly bound to each row", async () => {
  await mountMixed(0, false);
  const groupDetails = container.querySelector<HTMLDetailsElement>("details.group\\/steps")!;
  assert.equal(groupDetails.open, false);

  // Expand StepGroup
  await toggleDetails(groupDetails, true);
  assert.equal(groupDetails.open, true);

  const thinkingRows = () => [...container.querySelectorAll<HTMLDetailsElement>('[data-step-row="thinking"]')];
  const toolRows = () => [...container.querySelectorAll<HTMLDetailsElement>('[data-step-row="tool"]')];
  assert.equal(thinkingRows().length, 3);
  assert.equal(toolRows().length, 3);

  // Hover thinking #1, #2, #3 and tool #1, #2 in sequence
  const t1 = thinkingRows()[0]!.querySelector<HTMLElement>(":scope > summary")!;
  const t2 = thinkingRows()[1]!.querySelector<HTMLElement>(":scope > summary")!;
  const t3 = thinkingRows()[2]!.querySelector<HTMLElement>(":scope > summary")!;
  const b1 = toolRows()[0]!.querySelector<HTMLElement>(":scope > summary")!;
  const b2 = toolRows()[1]!.querySelector<HTMLElement>(":scope > summary")!;

  await moveHover(null, t1);
  assertOnlyHovered(t1, "thinking #1");

  await moveHover(t1, t2);
  assertOnlyHovered(t2, "thinking #2");

  await moveHover(t2, t3);
  assertOnlyHovered(t3, "thinking #3");

  await moveHover(t3, b1);
  assertOnlyHovered(b1, "tool #1");

  await moveHover(b1, b2);
  assertOnlyHovered(b2, "tool #2");

  // Open thinking #2 and verify ONLY thinking #2 is open; StepGroup stays open
  await toggleDetails(thinkingRows()[1]!, true);
  assert.equal(groupDetails.open, true);
  assert.equal(thinkingRows()[0]!.open, false);
  assert.equal(thinkingRows()[1]!.open, true);
  assert.equal(thinkingRows()[2]!.open, false);
  assert.equal(toolRows().some((d) => d.open), false);

  // Hover thinking #3 while thinking #2 is open
  await moveHover(b2, t3);
  assertOnlyHovered(t3, "thinking #3 while #2 open");

  // Collapse and re-expand StepGroup, then hover thinking #2
  await moveHover(t3, null);
  await toggleDetails(groupDetails, false);
  assert.equal(groupDetails.open, false);
  await toggleDetails(groupDetails, true);
  assert.equal(groupDetails.open, true);

  const t2After = thinkingRows()[1]!.querySelector<HTMLElement>(":scope > summary")!;
  await moveHover(null, t2After);
  assertOnlyHovered(t2After, "thinking #2 after re-expand");
});

test("stepRowKey gives distinct keys and preserves toolUseId identity when earlier items prepend", () => {
  const keysAt0 = MIXED_ITEMS.map((it, i) => stepRowKey(it, i));
  assert.equal(new Set(keysAt0).size, MIXED_ITEMS.length, "every row in the group has a unique key");

  // Prepend 10 earlier items (base shifts from 0 to 10)
  const keysAt10 = MIXED_ITEMS.map((it, i) => stepRowKey(it, 10 + i));
  assert.equal(new Set(keysAt10).size, MIXED_ITEMS.length);

  // Tool calls keep identical stable keys via toolUseId regardless of base shift
  assert.equal(keysAt0[1], "use:m-1");
  assert.equal(keysAt10[1], "use:m-1");
  assert.equal(keysAt0[4], "use:m-2");
  assert.equal(keysAt10[4], "use:m-2");

  // Non-id rows include kind, absolute index, and timestamp so distinct rows never collide
  assert.notEqual(keysAt0[0], keysAt0[3]);
  assert.notEqual(keysAt0[3], keysAt0[6]);
  assert.notEqual(keysAt0[0], keysAt10[0]);
});
