// Independent 2C ComposerModelChip + ComposerEffortChip keyboard navigation,
// closed/open Base UI Select typeahead, narrow effort differentiation,
// ComposerBox attachment scroll & toolbar wrapping, important placeholder
// contrast, and TraySummaryChip legacy-local / stale / blocked alerting.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
// Relative requests (`new Request("/api/...")`) resolve as on a page.
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { ComposerEffortChip, ComposerModelChip, shortEffortLabel } = await import("../src/features/sessions/composer-model-picker.js");
const { ComposerBox } = await import("../src/features/sessions/composer-box.js");
const { TraySummaryChip } = await import("../src/features/sessions/composer-tray-summary.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  await i18n.changeLanguage("en");
});

async function render(node: React.ReactNode): Promise<void> {
  await act(async () => root?.unmount());
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>));
}

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 30))));

/** Poll inside React `act` until `check()` holds, avoiding fixed-sleep races on slow runners. */
async function waitUntil(what: string, check: () => boolean, timeoutMs = 5_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (check()) return;
    await act(async () => void (await new Promise((r) => setTimeout(r, 10))));
  }
  assert.ok(check(), `timed out waiting for ${what}`);
}

async function key(k: string, target?: Element | null): Promise<void> {
  const el = target ?? document.activeElement ?? document.body;
  await act(async () => {
    el.dispatchEvent(new window.KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
    el.dispatchEvent(new window.KeyboardEvent("keyup", { key: k, bubbles: true, cancelable: true }));
  });
  await settle();
}

async function click(el: HTMLElement): Promise<void> {
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
}

async function hover(el: HTMLElement): Promise<void> {
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerenter", { bubbles: false, pointerType: "mouse" }));
    el.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, pointerType: "mouse", movementX: 1, movementY: 1 } as PointerEventInit));
    el.dispatchEvent(new window.MouseEvent("mousemove", { bubbles: true, movementX: 1, movementY: 1 } as MouseEventInit));
  });
  await settle();
}

/** Collect document-order tabbable elements, excluding hidden/inert/disabled/negative-tabIndex nodes. */
function documentTabbables(): HTMLElement[] {
  const candidates = [...document.querySelectorAll<HTMLElement>("button, input, textarea, select, a[href], [tabindex]")];
  return candidates.filter((el) => {
    if (el.closest("[hidden], [inert]")) return false;
    if ((el as HTMLButtonElement).disabled) return false;
    if (el.getAttribute("aria-hidden") === "true" && !el.hasAttribute("data-base-ui-focus-guard")) return false;
    return el.tabIndex >= 0;
  });
}

/** Real document-order Tab / Shift+Tab focus traversal without manually targeting popup internals. */
async function pressTab(shiftKey = false): Promise<void> {
  const active = (document.activeElement as HTMLElement | null) ?? document.body;
  const ev = new window.KeyboardEvent("keydown", { key: "Tab", shiftKey, bubbles: true, cancelable: true });
  await act(async () => {
    active.dispatchEvent(ev);
  });
  if (!ev.defaultPrevented) {
    const order = documentTabbables();
    const idx = order.indexOf(active);
    const next = shiftKey
      ? (idx > 0 ? order[idx - 1] : order[order.length - 1])
      : (idx >= 0 && idx + 1 < order.length ? order[idx + 1] : order[0]);
    if (next) {
      await act(async () => {
        next.focus();
      });
    }
  }
  await settle();
}

const MODELS = [
  { id: "alpha", label: "Alpha", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "xhigh" },
  { id: "beta", label: "Beta", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "xhigh" },
  { id: "bravo", label: "Bravo", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "xhigh" },
  { id: "compact", label: "Compact", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  { id: "gamma", label: "Gamma", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "xhigh" },
];

const FIVE_EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;

function PickerHarness({
  initialModel = "beta",
  initialEffort = "xhigh",
  effortDisabled = false,
  onPickModel,
  onPickEffort,
  trailing,
}: {
  initialModel?: string;
  initialEffort?: string;
  effortDisabled?: boolean;
  onPickModel?: (m: string) => void;
  onPickEffort?: (e: string) => void;
  trailing?: React.ReactNode;
}) {
  const [modelId, setModelId] = React.useState(initialModel);
  const [effort, setEffort] = React.useState(initialEffort);
  const active = MODELS.find((m) => m.id === modelId) ?? MODELS[0]!;
  const efforts = active.efforts ?? [];
  const resolvedEffort = efforts.includes(effort) ? effort : (active.defaultEffort ?? efforts[0] ?? null);
  return (
    <>
      <ComposerModelChip
        source="claude"
        models={MODELS}
        value={active.id}
        customId={null}
        onChange={(next) => {
          setModelId(next);
          const nextModel = MODELS.find((m) => m.id === next);
          if (nextModel?.efforts && !nextModel.efforts.includes(effort)) {
            setEffort(nextModel.defaultEffort ?? nextModel.efforts[0] ?? "medium");
          }
          onPickModel?.(next);
        }}
      />
      {resolvedEffort !== null && (
        <ComposerEffortChip
          value={resolvedEffort}
          options={efforts}
          onChange={(next) => {
            setEffort(next);
            onPickEffort?.(next);
          }}
          disabled={effortDisabled}
        />
      )}
      {trailing}
    </>
  );
}

const modelTrigger = () => container.querySelector<HTMLButtonElement>('[role="combobox"][aria-label="model"]')!;
const effortTrigger = () => container.querySelector<HTMLButtonElement>('[role="combobox"][aria-label="effort"]')!;
const openListbox = () =>
  [...document.querySelectorAll<HTMLElement>('[role="listbox"]')].find((l) => !l.closest("[hidden]")) ?? null;
const highlightedOption = () =>
  openListbox()?.querySelector<HTMLElement>('[role="option"][data-highlighted]')?.textContent?.trim() ?? null;

test("ComposerModelChip + ComposerEffortChip keyboard navigation: arrows open and move, Home/End and typeahead jump, Enter picks and restores focus, Escape cancels", async () => {
  const pickedModels: string[] = [];
  const pickedEfforts: string[] = [];
  await render(<PickerHarness onPickModel={(m) => pickedModels.push(m)} onPickEffort={(e) => pickedEfforts.push(e)} />);

  // 1. Model Select: ArrowDown opens on chosen option ("Beta"), arrows/Home/End/typeahead work, Escape cancels & restores focus.
  await act(async () => modelTrigger().focus());
  await settle();
  await key("ArrowDown");
  assert.ok(openListbox(), "ArrowDown opens the model list");
  assert.equal(highlightedOption(), "Beta", "initial focus lands on chosen model");
  assert.equal(document.activeElement?.textContent?.trim(), "Beta");

  await key("ArrowDown");
  assert.equal(highlightedOption(), "Bravo");
  await key("ArrowUp");
  await key("ArrowUp");
  assert.equal(highlightedOption(), "Alpha");
  await key("End");
  assert.equal(highlightedOption(), "custom…");
  await key("Home");
  assert.equal(highlightedOption(), "Alpha");

  // Typeahead starts after chosen "Beta" -> "Bravo", then wraps to "Beta".
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "typeahead starts after chosen Beta and lands on Bravo");
  await key("b");
  assert.equal(highlightedOption(), "Beta", "pressing b again wraps back to Beta");

  await key("Escape");
  assert.equal(openListbox(), null, "Escape closes model list");
  assert.deepEqual(pickedModels, [], "Escape makes no model selection");
  assert.equal(document.activeElement, modelTrigger(), "focus returns to model trigger after Escape");

  await key("ArrowDown");
  await key("ArrowDown");
  assert.equal(highlightedOption(), "Bravo");
  await key("Enter");
  assert.deepEqual(pickedModels, ["bravo"], "Enter commits highlighted model");
  assert.equal(openListbox(), null, "Enter closes model list");
  assert.equal(document.activeElement, modelTrigger(), "focus returns to model trigger after Enter");

  // 2. Coexisting Effort Select (matching main select.test.tsx:195-200): xhigh -> Home -> m -> max -> m -> medium.
  await act(async () => effortTrigger().focus());
  await settle();
  await key("ArrowDown");
  assert.ok(openListbox(), "ArrowDown opens effort list");
  assert.equal(highlightedOption(), "xhigh", "initial focus lands on active effort rung");
  await key("ArrowDown");
  assert.equal(highlightedOption(), "max");
  await key("ArrowUp");
  await key("ArrowUp");
  assert.equal(highlightedOption(), "high");
  await key("Home");
  assert.equal(highlightedOption(), "low");
  await key("m");
  assert.equal(highlightedOption(), "max", "typeahead starts after chosen xhigh and lands on max");
  await key("m");
  assert.equal(highlightedOption(), "medium", "pressing m again wraps to medium");
  await key("Escape");
  assert.equal(openListbox(), null);
  assert.deepEqual(pickedEfforts, []);
  assert.equal(document.activeElement, effortTrigger(), "focus returns to effort trigger after Escape");

  await key("ArrowDown");
  await key("ArrowUp");
  assert.equal(highlightedOption(), "high");
  await key("Enter");
  assert.deepEqual(pickedEfforts, ["high"], "Enter commits highlighted effort rung");
  assert.equal(openListbox(), null);
  assert.equal(document.activeElement, effortTrigger(), "focus returns to effort trigger after Enter");
});

test("ComposerModelChip + ComposerEffortChip expose exactly two independent Tab stops and traverse cleanly with real Tab", async () => {
  await render(
    <PickerHarness
      trailing={<button type="button" data-testid="after-picker">after</button>}
    />,
  );
  const comboboxes = [...container.querySelectorAll<HTMLButtonElement>('[role="combobox"]')];
  assert.equal(comboboxes.length, 2, "exactly two native Select triggers");
  assert.deepEqual(
    comboboxes.map((el) => [el.getAttribute("aria-label"), el.tabIndex]),
    [
      ["model", 0],
      ["effort", 0],
    ],
    "exactly two Tab stops (model then effort)",
  );

  await act(async () => modelTrigger().focus());
  await settle();
  assert.equal(document.activeElement, modelTrigger());
  await pressTab(false);
  assert.equal(document.activeElement, effortTrigger(), "Tab moves from model chip to effort chip");
  await pressTab(false);
  const afterBtn = container.querySelector<HTMLButtonElement>('[data-testid="after-picker"]')!;
  assert.equal(document.activeElement, afterBtn, "Tab moves from effort chip to following control");
  await pressTab(true);
  assert.equal(document.activeElement, effortTrigger(), "Shift+Tab returns to effort chip");
  await pressTab(true);
  assert.equal(document.activeElement, modelTrigger(), "Shift+Tab returns to model chip");
});

test("ComposerModelChip + ComposerEffortChip closed trigger typeahead commits directly for both coexisting selects", async () => {
  const pickedModels: string[] = [];
  const pickedEfforts: string[] = [];
  await render(
    <PickerHarness
      initialModel="beta"
      initialEffort="xhigh"
      onPickModel={(m) => pickedModels.push(m)}
      onPickEffort={(e) => pickedEfforts.push(e)}
    />,
  );

  // Closed model trigger commits directly without opening.
  await act(async () => modelTrigger().focus());
  await settle();
  assert.equal(openListbox(), null);
  await key("g");
  assert.deepEqual(pickedModels, ["gamma"], "closed model trigger directly commits Gamma");
  assert.equal(openListbox(), null);

  // Tab to coexisting closed effort trigger and commit directly without opening.
  await pressTab(false);
  assert.equal(document.activeElement, effortTrigger());
  assert.equal(openListbox(), null);
  await key("m");
  assert.deepEqual(pickedEfforts, ["max"], "closed effort trigger commits max after xhigh while coexisting with models");
  await key("m");
  assert.deepEqual(pickedEfforts, ["max", "medium"], "pressing m again on closed effort trigger wraps to medium");
  assert.equal(openListbox(), null);
});

test("ComposerModelChip + ComposerEffortChip typeahead clears prefix on miss so z then m matches instead of zm", async () => {
  await render(<PickerHarness initialModel="beta" initialEffort="xhigh" />);

  // Model list open: z misses and clears prefix so b matches Bravo.
  await act(async () => modelTrigger().focus());
  await settle();
  await key("ArrowDown");
  await key("Home");
  assert.equal(highlightedOption(), "Alpha");
  await key("z");
  assert.equal(highlightedOption(), "Alpha", "model miss leaves highlight unchanged");
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "model prefix cleared on miss so b matches Bravo");
  await key("Escape");

  // Coexisting effort list open: z misses and clears prefix so m matches max (not zm).
  await pressTab(false);
  await key("ArrowDown");
  await key("Home");
  assert.equal(highlightedOption(), "low");
  await key("z");
  assert.equal(highlightedOption(), "low", "effort miss leaves highlight unchanged");
  await key("m");
  assert.equal(highlightedOption(), "max", "effort prefix cleared on miss so m matches max (not zm)");
  await key("Escape");
});

test("ComposerModelChip + ComposerEffortChip typeahead keeps prefix before 750ms and resets after 750ms", async () => {
  await render(<PickerHarness initialModel="beta" initialEffort="xhigh" />);

  // Effort list: within 750ms (550ms) repeating m still cycles max -> medium; after 750ms (800ms) it resets to max.
  await act(async () => effortTrigger().focus());
  await settle();
  await key("ArrowDown");
  await key("Home");
  await key("m");
  assert.equal(highlightedOption(), "max", "first m after chosen xhigh jumps to max");
  await act(async () => void (await new Promise((r) => setTimeout(r, 550))));
  await key("m");
  assert.equal(highlightedOption(), "medium", "within 750ms (550ms), second m still cycles to medium");
  await act(async () => void (await new Promise((r) => setTimeout(r, 800))));
  await key("m");
  assert.equal(highlightedOption(), "max", "after 750ms reset (800ms), fresh m restarts from chosen xhigh -> max");
  await key("Escape");

  // Model list: after 750ms (800ms), fresh b restarts from chosen Beta -> Bravo again.
  await act(async () => modelTrigger().focus());
  await settle();
  await key("ArrowDown");
  await key("Home");
  await key("b");
  assert.equal(highlightedOption(), "Bravo");
  await act(async () => void (await new Promise((r) => setTimeout(r, 800))));
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "after 750ms reset, fresh b restarts from chosen Beta -> Bravo again");
  await key("Escape");
});

test("ComposerModelChip long list End and typeahead scroll focused option into view while hover preserves scroll", async () => {
  const longModels = [
    ...Array.from({ length: 28 }, (_, i) => ({
      id: `m-${i}`,
      label: `Model ${String(i + 1).padStart(2, "0")}`,
      efforts: ["low", "medium", "high"],
      defaultEffort: "medium",
    })),
    { id: "m-zulu", label: "Zulu Final", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  ];
  const scrollCalls: { text: string; arg: unknown }[] = [];
  const origScrollIntoView = window.HTMLElement.prototype.scrollIntoView;
  window.HTMLElement.prototype.scrollIntoView = function (arg?: unknown) {
    scrollCalls.push({ text: this.textContent?.trim() ?? "", arg });
  };
  try {
    await render(
      <ComposerModelChip
        source="claude"
        models={longModels}
        value={longModels[0]!.id}
        customId={null}
        onChange={() => {}}
      />,
    );
    await act(async () => modelTrigger().focus());
    await settle();
    await key("ArrowDown");
    scrollCalls.length = 0;

    // Keyboard End scrolls last option into view with block: "nearest".
    await key("End");
    assert.equal(highlightedOption(), "custom…");
    assert.ok(
      scrollCalls.some((c) => c.text === "custom…" && (c.arg as ScrollIntoViewOptions | undefined)?.block === "nearest"),
      `End must scroll focused item into view (calls: ${JSON.stringify(scrollCalls)})`,
    );

    // Keyboard typeahead ("z" -> "Zulu Final") scrolls matched item into view.
    await key("Home");
    scrollCalls.length = 0;
    await key("z");
    assert.equal(highlightedOption(), "Zulu Final");
    assert.ok(
      scrollCalls.some((c) => c.text === "Zulu Final" && (c.arg as ScrollIntoViewOptions | undefined)?.block === "nearest"),
      `typeahead must scroll matched item into view (calls: ${JSON.stringify(scrollCalls)})`,
    );

    // Mouse hover syncs focus without calling scrollIntoView (preventScroll only on hover).
    scrollCalls.length = 0;
    const secondOpt = [...openListbox()!.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => o.textContent?.trim() === "Model 02")!;
    await hover(secondOpt);
    assert.equal(highlightedOption(), "Model 02");
    assert.equal(document.activeElement, secondOpt);
    assert.equal(scrollCalls.length, 0, "mouse hover must not force scrollIntoView");
  } finally {
    window.HTMLElement.prototype.scrollIntoView = origScrollIntoView;
  }
});

test("ComposerModelChip custom input blur commits without stealing focus back while Enter/Escape commit or cancel", async () => {
  const picked: string[] = [];
  await render(
    <PickerHarness
      onPickModel={(m) => picked.push(m)}
      trailing={<textarea data-testid="composer-body" />}
    />,
  );
  const openCustom = async () => {
    await click(modelTrigger());
    const customOpt = [...openListbox()!.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => /custom/i.test(o.textContent ?? ""));
    assert.ok(customOpt, "custom option exists");
    await click(customOpt);
    await settle();
    const input = container.querySelector<HTMLInputElement>('input[aria-label="custom model id"]');
    assert.ok(input, "custom input mounted");
    return input;
  };
  const setInputValue = async (input: HTMLInputElement, value: string) => {
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
    await act(async () => {
      setter.call(input, value);
      input.dispatchEvent(new window.Event("input", { bubbles: true }));
    });
  };

  // 1. Blur onto textarea: commits custom ID and leaves focus on textarea.
  const input1 = await openCustom();
  await setInputValue(input1, "custom-blur-id");
  const body = container.querySelector<HTMLTextAreaElement>('[data-testid="composer-body"]')!;
  await act(async () => {
    body.focus();
  });
  await settle();
  assert.deepEqual(picked, ["custom-blur-id"], "blur commits typed custom model ID");
  assert.equal(container.querySelector('input[aria-label="custom model id"]'), null, "custom input unmounts");
  assert.equal(document.activeElement, body, "blur does not steal focus back from newly focused textarea");

  // 2. Enter commits and unmounts.
  const input2 = await openCustom();
  await setInputValue(input2, "custom-enter-id");
  await key("Enter", input2);
  await settle();
  assert.deepEqual(picked, ["custom-blur-id", "custom-enter-id"], "Enter commits typed custom model ID");
  assert.equal(container.querySelector('input[aria-label="custom model id"]'), null);

  // 3. Escape cancels without committing.
  const input3 = await openCustom();
  await setInputValue(input3, "should-cancel");
  await key("Escape", input3);
  await settle();
  assert.deepEqual(picked, ["custom-blur-id", "custom-enter-id"], "Escape cancels without committing");
});

test("ComposerModelChip + ComposerEffortChip mouse open and hover sync focus so Enter commits hovered item, closes popup, and restores focus", async () => {
  const pickedModels: string[] = [];
  const pickedEfforts: string[] = [];
  await render(<PickerHarness onPickModel={(m) => pickedModels.push(m)} onPickEffort={(e) => pickedEfforts.push(e)} />);

  // 1. Mouse-open model select, hover Gamma, press Enter -> commits Gamma, closes popup, returns focus to model trigger.
  await click(modelTrigger());
  const gammaOpt = [...openListbox()!.querySelectorAll<HTMLElement>('[role="option"]')].find((b) => b.textContent?.trim() === "Gamma")!;
  await hover(gammaOpt);
  assert.equal(highlightedOption(), "Gamma");
  assert.equal(document.activeElement, gammaOpt, "mouse hover syncs DOM focus to hovered model option");
  await key("Enter");
  assert.deepEqual(pickedModels, ["gamma"], "Enter commits hovered model");
  assert.equal(openListbox(), null, "Enter closes model popup after mouse open");
  assert.equal(document.activeElement, modelTrigger(), "focus returns to model trigger");

  // 2. Mouse-open effort select, hover low, press Enter -> commits low, closes popup, returns focus to effort trigger.
  await click(effortTrigger());
  const lowOpt = [...openListbox()!.querySelectorAll<HTMLElement>('[role="option"]')].find((b) => b.textContent?.trim() === "low")!;
  await hover(lowOpt);
  assert.equal(highlightedOption(), "low");
  assert.equal(document.activeElement, lowOpt, "mouse hover syncs DOM focus to hovered effort option");
  await key("Enter");
  assert.deepEqual(pickedEfforts, ["low"], "Enter commits hovered effort");
  assert.equal(openListbox(), null, "Enter closes effort popup after mouse open");
  assert.equal(document.activeElement, effortTrigger(), "focus returns to effort trigger");
});

test("ComposerEffortChip disabled trigger does not open by pointer or keyboard", async () => {
  await render(<PickerHarness effortDisabled />);
  await click(effortTrigger());
  assert.equal(openListbox(), null);
  await act(async () => effortTrigger().focus());
  await key("ArrowDown");
  assert.equal(openListbox(), null);
});

test("ComposerEffortChip distinguishes all 5 effort rungs via aria-hidden short badge and aria-describedby full rung while keeping exact raw textContent", async () => {
  const shortLabels = FIVE_EFFORTS.map((r) => shortEffortLabel(r));
  assert.equal(new Set(shortLabels).size, FIVE_EFFORTS.length, `all 5 short labels are unique (${shortLabels.join(", ")})`);
  for (const rung of FIVE_EFFORTS) {
    await render(<PickerHarness initialModel="alpha" initialEffort={rung} />);
    const btn = effortTrigger();
    assert.equal(btn.getAttribute("aria-label"), "effort");
    assert.equal(btn.textContent, rung, "effort trigger textContent stays exact raw CLI identifier");
    const shortEl = btn.querySelector<HTMLElement>("[data-effort-short]");
    assert.ok(shortEl, "separate short-label element renders");
    assert.equal(shortEl.getAttribute("aria-hidden"), "true", "short label is aria-hidden");
    assert.equal(shortEl.getAttribute("data-effort-short"), shortEffortLabel(rung));
    const descId = btn.getAttribute("aria-describedby");
    assert.ok(descId, "effort trigger sets aria-describedby");
    const descEl = document.getElementById(descId);
    assert.ok(descEl, "aria-describedby target exists in DOM");
    assert.match(descEl.className, /\bsr-only\b/, "description uses sr-only instead of display:none");
    assert.ok((descEl.textContent ?? "").includes(rung), `accessible description carries full rung "${rung}" independently of title`);
  }
});

test("ComposerBox bounds attachment strip height, allows bottom bar wrapping, keeps custom model input shrinkable, and uses faint contrast for important placeholders", async () => {
  const many = Array.from({ length: 20 }, (_, i) => ({
    key: `a-${i}`,
    name: `very-long-attachment-filename-number-${i}.png`,
    isImage: true,
    status: "ready" as const,
    path: `/uploads/u-${i}.png`,
  }));
  const attachments = {
    attachments: many,
    latest: () => many,
    addFiles: () => {},
    remove: () => {},
    clear: () => {},
    take: () => {},
    putBack: () => [],
    refused: [],
    heldBack: 0,
    heldBackFor: undefined,
    anyUploading: false,
    anyFailed: false,
  };
  const transport = {
    fetch: async () => Response.json({ composerSend: "enter" }),
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "Workstation", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine={LOCAL}>
        <ComposerBox
          attachments={attachments}
          text=""
          onText={() => {}}
          disabled
          allowVoice={false}
          placeholder="the device is offline — this is a read-only copy"
          placeholderImportant
          onSubmit={() => {}}
          send={{ disabled: true, label: "send", busy: false }}
        />
      </MachineProvider>
    </QueryClientProvider>,
  );
  const strip = container.querySelector<HTMLElement>("[data-attachments-strip]");
  assert.ok(strip, "attachment strip renders");
  assert.match(strip.className, /\bmax-h-/, "attachment strip caps height");
  assert.match(strip.className, /\boverflow-y-auto\b/, "attachment strip scrolls internally");

  const bar = container.querySelector<HTMLElement>("[data-composer-bar]");
  assert.ok(bar, "bottom bar renders");
  assert.match(bar.className, /\bflex-wrap\b/, "bottom bar wraps instead of overlapping on narrow widths");

  const area = container.querySelector<HTMLTextAreaElement>("textarea")!;
  assert.match(area.className, /\bplaceholder:text-faint\b/, "important placeholder uses >= 4.5:1 faint tone");
  assert.doesNotMatch(area.className, /\bdisabled:opacity-40\b/, "disabled state does not wash out important placeholder below 4.5:1");

  // Open custom model input and confirm it can shrink rather than forcing fixed 176px overflow.
  await render(<PickerHarness />);
  await click(modelTrigger());
  const customOpt = [...openListbox()!.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => /custom/i.test(o.textContent ?? ""));
  assert.ok(customOpt, "custom model option exists");
  await click(customOpt);
  const input = container.querySelector<HTMLInputElement>('input[aria-label="custom model id"]');
  assert.ok(input, "custom model input renders");
  assert.match(input.className, /\bmax-w-full\b/, "custom model input is capped to container width");
  assert.match(input.className, /\bmin-w-0\b/, "custom model input can shrink on narrow 390px viewports");
  assert.doesNotMatch(input.className, /\bshrink-0\b/, "custom model input can shrink on narrow viewports");
});

test("NewSessionTraySummaryChip surfaces legacy local low quota, stale doubt (~), and blocked alerts", async () => {
  const info = {
    key: LOCAL,
    name: "Workstation",
    state: "online" as const,
    since: 0,
    canManage: true,
    live: "live" as const,
    path: { kind: "direct" as const, rttMs: 14 },
  };
  const baseAccount = {
    accounts: [],
    value: null,
    onSelect: () => {},
    allowAuto: false,
    legacyLocal: { state: "signed_in" as const, rest: [], isDefault: false },
    provider: "claude" as const,
  };
  // 1. Legacy local login with 8% remaining -> shows "local login" + 8% + failed signal (not latency/account).
  await render(
    <TraySummaryChip
      info={info}
      summary={{
        kind: "new",
        account: baseAccount,
        quota: {
          accounts: [],
          claude: {
            plan: "Pro",
            updatedAt: new Date().toISOString(),
            windows: [{ label: "5h", usedPercent: 92, remainingPercent: 8, windowMinutes: 300, resetsAt: new Date(Date.now() + 3600_000).toISOString() }],
          },
          codex: null,
        },
      }}
    />,
  );
  const legacyBtn = container.querySelector<HTMLButtonElement>("[data-tray-summary]")!;
  assert.equal(legacyBtn.getAttribute("data-signal"), "failed", "legacy local low quota triggers failed alert");
  assert.match(legacyBtn.textContent ?? "", /local login/, "shows local login label instead of latency");
  assert.match(legacyBtn.textContent ?? "", /8%/, "shows remaining percentage");

  // 2. Regular account with stale quota (> 1h old) -> shows ~ marker and warn signal.
  const staleAt = new Date(Date.now() - 3 * 3600_000).toISOString();
  await render(
    <TraySummaryChip
      info={info}
      summary={{
        kind: "new",
        account: {
          accounts: [{ id: "acc-1", label: "Work", provider: "claude", kind: "oauth_token", email: "dev@example.test", usageEnabled: true, rotation: true, rest: [] }],
          value: "acc-1",
          onSelect: () => {},
          allowAuto: true,
          provider: "claude",
        },
        quota: {
          accounts: [
            {
              id: "acc-1",
              label: "Work",
              provider: "claude",
              kind: "oauth_token",
              usageEnabled: true,
              updatedAt: staleAt,
              windows: [{ label: "5h", usedPercent: 20, remainingPercent: 80, windowMinutes: 300, resetsAt: new Date(Date.now() + 3600_000).toISOString() }],
            },
          ],
          claude: null,
          codex: null,
        },
      }}
    />,
  );
  const staleBtn = container.querySelector<HTMLButtonElement>("[data-tray-summary]")!;
  assert.equal(staleBtn.getAttribute("data-signal"), "warn", "stale account quota surfaces warn signal");
  assert.match(staleBtn.textContent ?? "", /80%~/, "stale account quota carries ~ marker");

  // 3. Blocked account -> failed alert and ! marker.
  await render(
    <TraySummaryChip
      info={info}
      summary={{
        kind: "new",
        account: {
          accounts: [{ id: "acc-1", label: "Work", provider: "codex", kind: "oauth_token", email: "dev@example.test", usageEnabled: true, rotation: true, rest: [] }],
          value: "acc-1",
          onSelect: () => {},
          allowAuto: true,
          provider: "codex",
        },
        quota: {
          accounts: [
            {
              id: "acc-1",
              label: "Work",
              provider: "codex",
              kind: "oauth_token",
              usageEnabled: true,
              blocked: true,
              updatedAt: new Date().toISOString(),
              windows: [],
            },
          ],
          claude: null,
          codex: null,
        },
      }}
    />,
  );
  const blockedBtn = container.querySelector<HTMLButtonElement>("[data-tray-summary]")!;
  assert.equal(blockedBtn.getAttribute("data-signal"), "failed", "blocked account surfaces failed signal");
  assert.match(blockedBtn.textContent ?? "", /!/, "blocked account renders ! indicator");

  // 4. Env account with no quota windows (doubt=unknown) stays neutral (no false yellow warn).
  await render(
    <TraySummaryChip
      info={info}
      summary={{
        kind: "new",
        account: {
          accounts: [{ id: "acc-env", label: "API Env", provider: "claude", kind: "env", usageEnabled: false, rotation: false, rest: [] }],
          value: "acc-env",
          onSelect: () => {},
          allowAuto: true,
          provider: "claude",
        },
        quota: { accounts: [], claude: null, codex: null },
      }}
    />,
  );
  const envBtn = container.querySelector<HTMLButtonElement>("[data-tray-summary]")!;
  assert.equal(envBtn.getAttribute("data-signal"), null, "env account without quota windows stays neutral (not warn)");
  assert.doesNotMatch(envBtn.textContent ?? "", /~/, "no ~ doubt marker without quota windows");

  // 5. Signed-out local login without quota windows still surfaces warn independently.
  await render(
    <TraySummaryChip
      info={info}
      summary={{
        kind: "new",
        account: {
          ...baseAccount,
          legacyLocal: { state: "signed_out" as const, rest: [], isDefault: false },
        },
        quota: { accounts: [], claude: null, codex: null },
      }}
    />,
  );
  const signedOutBtn = container.querySelector<HTMLButtonElement>("[data-tray-summary]")!;
  assert.equal(signedOutBtn.getAttribute("data-signal"), "warn", "signed-out login preserves warn alert independently");
});

test("DevicePicker tray trigger marks offline DesktopIcon with data-signal=offline", async () => {
  const { DevicePicker } = await import("../src/features/machines/device-picker.js");
  const transport = {
    fetch: async () => Response.json({}),
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
  registry.openMachine("m-off", transport, {
    info: constantStore({ key: "m-off", name: "Offline Mac", state: "offline" as const, since: 0, canManage: true, live: "copy" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  registry.openMachine("m-on", transport, {
    info: constantStore({ key: "m-on", name: "Online Mac", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  registry.setShell("hub", "m-off");
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine="m-off">
        <DevicePicker tray value="m-off" onSelect={() => {}} />
      </MachineProvider>
    </QueryClientProvider>,
  );
  const icon = container.querySelector('[data-testid="device-picker"] svg[data-signal="offline"]');
  assert.ok(icon, "offline DevicePicker tray DesktopIcon carries V4 data-signal=offline");
});

test("SessionComposerTray lifts shared checklist/quota queries once and gates quota probing on stateIn", async () => {
  const { SessionComposerTray } = await import("../src/features/sessions/composer-tray.js");
  const hits: string[] = [];
  const transport = {
    fetch: async (req: Request) => {
      const path = new URL(req.url).pathname;
      hits.push(path);
      if (path.endsWith("/checklist")) {
        return Response.json({ done: 1, total: 2, items: [{ id: "1", title: "Step 1", status: "completed" }] });
      }
      if (path === "/api/stats/quota") {
        return Response.json({ accounts: [], claude: null, codex: null });
      }
      if (path === "/api/accounts") {
        return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      }
      if (path === "/api/accounts/start") {
        return Response.json({ methods: [] });
      }
      return Response.json({});
    },
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "Workstation", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const detail = {
    summary: { id: "s-1", source: "claude", title: "Test", cwd: "/work/app", gitBranch: "main" },
    account: { id: "acc-1", label: "Work" },
    contextTokens: 20_000,
    contextWindow: 200_000,
  } as unknown as Parameters<typeof SessionComposerTray>[0]["detail"];

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-1" detail={detail} toolTick={0} stateIn={false} />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await settle();
  assert.equal(hits.filter((p) => p === "/api/stats/quota").length, 0, "stateIn=false must not probe /api/stats/quota");
  assert.equal(hits.filter((p) => p === "/api/accounts").length, 0, "stateIn=false must not mount useLocalAccountSupport / /api/accounts");
  assert.equal(hits.filter((p) => p === "/api/accounts/start").length, 0, "stateIn=false must not probe /api/accounts/start");
  assert.equal(hits.filter((p) => p.endsWith("/checklist")).length, 1, "checklist is queried once (not duplicated across wide + narrow)");

  // ACP source with stateIn=true must also never mount quota or /api/accounts/start probes.
  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="acp" id="s-1" detail={detail} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await settle();
  assert.equal(hits.filter((p) => p === "/api/stats/quota").length, 0, "ACP must not probe /api/stats/quota");
  assert.equal(hits.filter((p) => p === "/api/accounts/start").length, 0, "ACP must not probe /api/accounts/start");

  // Transitioning back to claude with stateIn=true mounts quota hooks once (and keeps checklist cached).
  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-1" detail={detail} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await settle();
  assert.equal(hits.filter((p) => p === "/api/stats/quota").length, 1, "stateIn=true enables shared quota query once");
  assert.ok(hits.some((p) => p === "/api/accounts/start"), "live claude with unknown account protocol exercises /api/accounts/start probe");
});

test("SessionComposerTray omits device/dir/branch/connection and renders nothing when quota, context, and checklist are all absent", async () => {
  const { ComposerTrayTop, SessionComposerTray } = await import("../src/features/sessions/composer-tray.js");
  const { ComposerBox } = await import("../src/features/sessions/composer-box.js");
  const emptyTransport = {
    fetch: async () => new Response(null, { status: 404 }),
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
  const infoWithRelay = {
    key: LOCAL,
    name: "Workstation",
    state: "online" as const,
    since: 0,
    canManage: true,
    live: "live" as const,
    path: { kind: "relay" as const, relay: "relay-1", rttMs: 18 },
  };
  registry.openMachine(LOCAL, emptyTransport, {
    info: constantStore(infoWithRelay),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  // 1. Existing session with context: tray top renders wide-only for desktop context readout, omits device/dir/branch/connection,
  //    and moves the narrow summary chip out of the top bar (into the bottom toolbar via SessionNarrowSummaryChip).
  const activeDetail = {
    summary: { id: "s-active", source: "claude", title: "Active", cwd: "/work/app", gitBranch: "feat/demo" },
    account: { id: "acc-1", label: "Work" },
    contextTokens: 40_000,
    contextWindow: 200_000,
  } as unknown as Parameters<typeof SessionComposerTray>[0]["detail"];
  const qc1 = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qc1}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-active" detail={activeDetail} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await settle();
  const topEl = container.querySelector<HTMLElement>("[data-composer-tray-top]");
  assert.ok(topEl, "active session renders tray top for wide context readout");
  assert.equal(topEl.getAttribute("data-composer-tray-top"), "wide", "existing session top bar is wide-only (>= 40rem)");
  assert.match(topEl.className, /\bhidden\b/, "existing session top bar is hidden below 40rem");
  assert.match(topEl.className, /@\[40rem\]\/tray:flex/, "existing session top bar shows at >= 40rem");
  assert.equal(container.querySelector("[data-tray-device]"), null, "existing session omits device badge");
  assert.equal(container.querySelector("[data-tray-dir]"), null, "existing session omits directory badge");
  assert.equal(container.querySelector("[data-tray-branch]"), null, "existing session omits git branch badge");
  assert.equal(container.querySelector("[data-tray-latency]"), null, "existing session omits relay/latency readout");
  assert.ok(container.querySelector("[data-tray-extra]"), "existing session keeps wide run-context slot");
  assert.equal(container.querySelector("[data-composer-tray-top] [data-tray-summary]"), null, "existing session top bar no longer renders narrow summary chip");

  // 2. Existing session with no quota, no context, no checklist (e.g. ACP session without data sources):
  //    never enters loading state, renders no tray top bar, and ComposerBox keeps tray chrome conditional on [data-composer-tray-top].
  const emptyDetail = {
    summary: { id: "s-empty", source: "acp", title: "Empty", cwd: "/work/app", gitBranch: "main" },
    account: null,
    contextTokens: null,
    contextWindow: 0,
  } as unknown as Parameters<typeof SessionComposerTray>[0]["detail"];
  const qc2 = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qc2}>
      <MachineProvider machine={LOCAL}>
        <ComposerBox
          tray={<SessionComposerTray source="acp" id="s-empty" detail={emptyDetail} toolTick={0} stateIn />}
          attachments={{ attachments: [], refused: [], heldBack: 0, anyFailed: false, addFiles: () => undefined, remove: () => undefined }}
          text=""
          onText={() => undefined}
          disabled={false}
          onSubmit={() => undefined}
          placeholder="Message"
          send={{ disabled: true, label: "Send", busy: false }}
        />
      </MachineProvider>
    </QueryClientProvider>,
  );
  assert.equal(container.querySelector("[data-composer-tray-top]"), null, "ACP session with no data sources never renders tray top while mounting");
  await settle();
  assert.equal(container.querySelector("[data-composer-tray-top]"), null, "empty session tray renders no top bar");
  assert.equal(container.querySelector("[data-tray-summary]"), null, "empty session tray renders no summary chip");
  const trayShell = container.querySelector<HTMLElement>("[data-composer-tray]");
  assert.ok(trayShell, "ComposerBox renders tray wrapper");
  assert.match(trayShell.className, /has-\[\[data-composer-tray-top\]\]:border/, "tray chrome applies only when [data-composer-tray-top] exists");
  assert.doesNotMatch(trayShell.className, /(?:^|\s)border(?:\s|$)/, "empty tray shell carries no unconditional border");

  // 3. Narrow SessionTraySummaryChip omits connection even when device is offline with relay info.
  const offlineInfo = { ...infoWithRelay, state: "offline" as const };
  await render(
    <TraySummaryChip
      info={offlineInfo}
      summary={{ kind: "session", quota: null, checklist: null, contextTokens: null, contextWindow: 0 }}
    />,
  );
  assert.equal(container.querySelector("[data-tray-summary]"), null, "session summary chip returns null when only connection state exists");

  // 4. New-session ComposerTrayTop places connection status immediately after the device control and before directory,
  //    splitting relay (truncatable) from latency (non-shrinking).
  await render(
    <QueryClientProvider client={qc2}>
      <MachineProvider machine={LOCAL}>
        <ComposerTrayTop
          deviceControl={<button type="button" data-testid="mock-device">Workstation</button>}
          directoryControl={<button type="button" data-chip="directory">docs-site</button>}
          extra={<span>Account</span>}
          summary={{ kind: "new" }}
        />
      </MachineProvider>
    </QueryClientProvider>,
  );
  const leftGroup = container.querySelector("[data-composer-tray-top] > div");
  assert.ok(leftGroup, "new-session tray renders left group");
  const children = [...leftGroup.children];
  const devIdx = children.findIndex((el) => el.getAttribute("data-testid") === "mock-device");
  const latIdx = children.findIndex((el) => el.hasAttribute("data-tray-latency"));
  const dirIdx = children.findIndex((el) => el.getAttribute("data-chip") === "directory");
  assert.equal(devIdx, 0, "device control comes first");
  assert.equal(latIdx, 1, "connection status immediately follows device control");
  assert.equal(dirIdx, 2, "directory control follows connection status");
  const relayEl = container.querySelector<HTMLElement>("[data-tray-relay]");
  const rttEl = container.querySelector<HTMLElement>("[data-tray-rtt]");
  assert.ok(relayEl && relayEl.classList.contains("truncate"), "relay name truncates independently");
  assert.ok(rttEl && rttEl.classList.contains("shrink-0") && rttEl.textContent?.includes("18 ms"), "latency stays shrink-0 beside relay");
});

test("SessionComposerTray reserves top bar while quota/checklist are loading, renders when data arrives, and collapses when settled empty", async () => {
  const { SessionComposerTray } = await import("../src/features/sessions/composer-tray.js");
  let resolveChecklist!: (r: Response) => void;
  let resolveQuota!: (r: Response) => void;
  const resetDeferred = () => ({
    checklist: new Promise<Response>((r) => {
      resolveChecklist = r;
    }),
    quota: new Promise<Response>((r) => {
      resolveQuota = r;
    }),
  });

  // Case A: loading -> settles with checklist data (no height jump between loading and loaded).
  let pending = resetDeferred();
  const deferredTransport = {
    fetch: async (req: Request) => {
      const path = new URL(req.url).pathname;
      if (path.endsWith("/checklist")) return pending.checklist;
      if (path === "/api/stats/quota") return pending.quota;
      if (path === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      return new Response(null, { status: 404 });
    },
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
  registry.openMachine(LOCAL, deferredTransport, {
    info: constantStore({ key: LOCAL, name: "Workstation", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const detailNoContext = {
    summary: { id: "s-load", source: "claude", title: "Loading", cwd: "/work/app", gitBranch: "main" },
    account: null,
    contextTokens: null,
    contextWindow: 0,
  } as unknown as Parameters<typeof SessionComposerTray>[0]["detail"];

  const qcA = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qcA}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-load" detail={detailNoContext} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  // While loading: top bar is reserved to prevent layout jump, without fake controls.
  assert.ok(container.querySelector("[data-composer-tray-top]"), "reserves tray top bar while quota/checklist are loading");
  assert.equal(container.querySelector("[data-tray-extra]"), null, "no empty extra slot while loading");
  assert.equal(container.querySelector("[data-tray-summary]"), null, "no summary chip while loading");

  // Resolve checklist with real data, quota empty -> top bar stays mounted and renders checklist.
  resolveChecklist(Response.json({ done: 1, total: 2, items: [{ id: "1", title: "Step", status: "completed" }] }));
  resolveQuota(Response.json({ accounts: [], claude: null, codex: null }));
  await settle();
  assert.ok(container.querySelector("[data-composer-tray-top]"), "keeps tray top bar once checklist data arrives");
  assert.ok(container.querySelector("[data-tray-extra]")?.textContent?.includes("1/2"), "renders loaded checklist readout");

  // Case B: loading -> both quota and checklist settle empty -> top bar collapses cleanly.
  pending = resetDeferred();
  const qcB = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qcB}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-load-empty" detail={detailNoContext} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  assert.ok(container.querySelector("[data-composer-tray-top]"), "reserves tray top bar while queries are in flight");
  resolveChecklist(new Response(null, { status: 404 }));
  resolveQuota(Response.json({ accounts: [], claude: null, codex: null }));
  await settle();
  assert.equal(container.querySelector("[data-composer-tray-top]"), null, "unmounts tray top bar once all sources settle empty");
});

test("SessionComposerTray skips loading reservation on offline read-only copies and reserves on online stateIn=false copies", async () => {
  const { SessionComposerTray } = await import("../src/features/sessions/composer-tray.js");
  let resolveChecklist!: (r: Response) => void;
  let checklistPending = new Promise<Response>((r) => {
    resolveChecklist = r;
  });
  const transport = {
    fetch: async (req: Request) => {
      const path = new URL(req.url).pathname;
      if (path.endsWith("/checklist")) return checklistPending;
      return new Response(null, { status: 404 });
    },
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
  const detailNoContext = {
    summary: { id: "s-copy", source: "claude", title: "Copy", cwd: "/work/app", gitBranch: "main" },
    account: null,
    contextTokens: null,
    contextWindow: 0,
  } as unknown as Parameters<typeof SessionComposerTray>[0]["detail"];

  // Offline read-only copy: never reserves an empty top bar while checklist is pending.
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "Workstation", state: "offline" as const, since: 0, canManage: true, live: "offline" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const qcOffline = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qcOffline}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-copy-offline" detail={detailNoContext} toolTick={0} stateIn={false} />
      </MachineProvider>
    </QueryClientProvider>,
  );
  assert.equal(container.querySelector("[data-composer-tray-top]"), null, "offline read-only copy does not reserve an empty top bar");

  // Online copy (stateIn=false, catching up to live): reserves while checklist loads, then collapses when empty.
  checklistPending = new Promise<Response>((r) => {
    resolveChecklist = r;
  });
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "Workstation", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const qcOnline = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qcOnline}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-copy-online" detail={detailNoContext} toolTick={0} stateIn={false} />
      </MachineProvider>
    </QueryClientProvider>,
  );
  assert.ok(container.querySelector("[data-composer-tray-top]"), "online stateIn=false copy reserves top bar while checklist is loading");
  assert.equal(container.querySelector("[data-tray-extra]"), null, "no fake controls while loading");
  resolveChecklist(new Response(null, { status: 404 }));
  await settle();
  assert.equal(container.querySelector("[data-composer-tray-top]"), null, "collapses once online copy checklist settles empty");
});

test("SessionComposerTray collapses after quota request throws and keeps waiting while legacy localSupport is pending", async () => {
  const { SessionComposerTray } = await import("../src/features/sessions/composer-tray.js");
  const detailNoContext = {
    summary: { id: "s-edge", source: "claude", title: "Edge", cwd: "/work/app", gitBranch: "main" },
    account: null,
    contextTokens: null,
    contextWindow: 0,
  } as unknown as Parameters<typeof SessionComposerTray>[0]["detail"];

  // 1. Quota fetch rejects -> once settled, top bar unmounts cleanly instead of staying stuck in loading.
  let rejectQuota!: (err: Error) => void;
  const quotaFailure = new Promise<Response>((_res, rej) => {
    rejectQuota = rej;
  });
  registry.openMachine(
    LOCAL,
    {
      fetch: async (req: Request) => {
        const path = new URL(req.url).pathname;
        if (path.endsWith("/checklist")) return new Response(null, { status: 404 });
        if (path === "/api/stats/quota") return quotaFailure;
        if (path === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
        return new Response(null, { status: 404 });
      },
      socketUrl: async (p: string) => p,
      openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
    },
    {
      info: constantStore({ key: LOCAL, name: "Workstation", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    },
  );
  const qcErr = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qcErr}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-quota-err" detail={detailNoContext} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  assert.ok(container.querySelector("[data-composer-tray-top]"), "reserves top bar while quota fetch is in flight");
  rejectQuota(new Error("network failed"));
  await settle();
  assert.equal(container.querySelector("[data-composer-tray-top]"), null, "collapses top bar after quota fetch throws");

  // 2. Legacy quota candidate arrives before localSupport is ready -> keeps reserving until accounts/probe settle, then renders quota.
  let resolveAccounts!: (r: Response) => void;
  const accountsPending = new Promise<Response>((r) => {
    resolveAccounts = r;
  });
  registry.openMachine(
    LOCAL,
    {
      fetch: async (req: Request) => {
        const path = new URL(req.url).pathname;
        if (path.endsWith("/checklist")) return new Response(null, { status: 404 });
        if (path === "/api/stats/quota") {
          return Response.json({
            accounts: [],
            claude: {
              plan: "Pro",
              updatedAt: new Date().toISOString(),
              windows: [{ label: "5h", usedPercent: 42, remainingPercent: 58, windowMinutes: 300, resetsAt: new Date(Date.now() + 3600_000).toISOString() }],
            },
            codex: null,
          });
        }
        if (path === "/api/accounts") return accountsPending;
        if (path === "/api/accounts/start") return new Response(null, { status: 404 });
        return new Response(null, { status: 404 });
      },
      socketUrl: async (p: string) => p,
      openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
    },
    {
      info: constantStore({ key: LOCAL, name: "Workstation", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    },
  );
  const qcLegacy = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await render(
    <QueryClientProvider client={qcLegacy}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-legacy-wait" detail={detailNoContext} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await settle();
  assert.ok(container.querySelector("[data-composer-tray-top]"), "keeps top bar reserved while localSupport is pending with legacy quota candidate");
  assert.equal(container.querySelector("[data-tray-extra]"), null, "does not render legacy quota until localSupport settles");

  resolveAccounts(Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null }));
  await settle();
  assert.ok(container.querySelector("[data-composer-tray-top]"), "keeps top bar mounted once legacy quota resolves");
  assert.ok(container.querySelector("[data-tray-extra]")?.textContent?.includes("58%"), "renders legacy quota readout once localSupport resolves as legacy");
});

test("SessionTrayStateProvider mounts narrow summary chip inside [data-composer-bar] after effort, hides top bar below 40rem, and shares one query", async () => {
  const { SessionComposerTray, SessionNarrowSummaryChip, SessionTrayStateProvider } = await import("../src/features/sessions/composer-tray.js");
  const hits: string[] = [];
  let resolveChecklist!: (r: Response) => void;
  const checklistPending = new Promise<Response>((r) => {
    resolveChecklist = r;
  });
  let resolveQuota!: (r: Response) => void;
  const quotaPending = new Promise<Response>((r) => {
    resolveQuota = r;
  });
  registry.openMachine(
    LOCAL,
    {
      fetch: async (req: Request) => {
        const path = new URL(req.url).pathname;
        hits.push(path);
        if (path.endsWith("/checklist")) return checklistPending;
        if (path === "/api/stats/quota") return quotaPending;
        if (path === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
        if (path === "/api/accounts/start") return Response.json({ methods: [] });
        return new Response(null, { status: 404 });
      },
      socketUrl: async (p: string) => p,
      openSocket: () => ({ readyState: 0, binaryType: "blob" as const, send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
    },
    {
      info: constantStore({ key: LOCAL, name: "Workstation", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    },
  );
  const detailNoContext = {
    summary: { id: "s-inline", source: "claude", title: "Inline", cwd: "/work/shop-api", gitBranch: "main" },
    account: { id: "acc-1", label: "Work" },
    contextTokens: null,
    contextWindow: 0,
  } as unknown as Parameters<typeof SessionTrayStateProvider>[0]["detail"];

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const noopAttach = { attachments: [], refused: [], heldBack: 0, anyFailed: false, addFiles: () => undefined, remove: () => undefined };
  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine={LOCAL}>
        <SessionTrayStateProvider source="claude" id="s-inline" detail={detailNoContext} toolTick={0} stateIn>
          <ComposerBox
            tray={<SessionComposerTray />}
            attachments={noopAttach}
            text=""
            onText={() => undefined}
            disabled={false}
            onSubmit={() => undefined}
            placeholder="Message"
            shrinkLeft
            chips={
              <>
                <ComposerModelChip
                  source="claude"
                  models={[{ id: "model-a", label: "Model A Extended Reasoning Preview", efforts: ["low", "high"], defaultEffort: "high" }]}
                  value="model-a"
                  customId={null}
                  onChange={() => undefined}
                />
                <ComposerEffortChip value="high" options={["low", "high"]} onChange={() => undefined} />
                <SessionNarrowSummaryChip />
              </>
            }
            send={{ disabled: true, label: "Send", busy: false }}
          />
        </SessionTrayStateProvider>
      </MachineProvider>
    </QueryClientProvider>,
  );

  // While loading (before quota/checklist settle): top bar is wide-only (never occupies space < 40rem) and narrow chip is absent.
  const loadingTop = container.querySelector<HTMLElement>("[data-composer-tray-top]");
  assert.ok(loadingTop, "reserves wide-only top bar while loading");
  assert.equal(loadingTop.getAttribute("data-composer-tray-top"), "wide", "loading top bar is wide-only so < 40rem never shows an empty row");
  assert.match(loadingTop.className, /\bhidden\b.*@\[40rem\]\/tray:flex/, "loading top bar stays display:none below 40rem");
  assert.equal(container.querySelector("[data-composer-bar] [data-tray-summary]"), null, "no empty narrow summary chip while loading");

  // Resolve checklist and quota -> single query each, narrow chip appears inside [data-composer-bar] immediately after effort.
  resolveChecklist(Response.json({ done: 1, total: 2, items: [{ id: "1", title: "Step", status: "completed" }] }));
  resolveQuota(
    Response.json({
      accounts: [
        {
          id: "acc-1",
          label: "Work",
          provider: "claude",
          kind: "oauth_token",
          usageEnabled: true,
          updatedAt: new Date().toISOString(),
          source: "session",
          windows: [{ label: "5h", usedPercent: 89, remainingPercent: 11, windowMinutes: 300, resetsAt: new Date(Date.now() + 3600_000).toISOString() }],
        },
      ],
      claude: null,
      codex: null,
    }),
  );
  await waitUntil(
    "narrow summary chip and checklist readout to commit",
    () =>
      Boolean(container.querySelector("[data-composer-bar] [data-tray-summary]")?.textContent?.includes("11%")) &&
      Boolean(container.querySelector("[data-tray-extra]")?.textContent?.includes("1/2")),
  );
  assert.equal(hits.filter((p) => p.endsWith("/checklist")).length, 1, "shared checklist query runs once");
  assert.equal(hits.filter((p) => p === "/api/stats/quota").length, 1, "shared quota query runs once");

  const trayEl = container.querySelector<HTMLElement>("[data-composer-tray]");
  assert.ok(trayEl, "tray wrapper exists");
  assert.ok(trayEl.parentElement?.className.includes("@container/tray"), "outer @container/tray wraps [data-composer-tray] so @[40rem]/tray applies to it");
  assert.match(trayEl.className, /has-\[\[data-composer-tray-top=always\]\]:border/, "new-session always top bar always gets tray border");
  assert.match(trayEl.className, /@\[40rem\]\/tray:has-\[\[data-composer-tray-top\]\]:border/, "wide-only top bar gets tray border only at >= 40rem");

  assert.equal(container.querySelector("[data-composer-tray-top] [data-tray-summary]"), null, "summary chip is not inside top bar");
  const bar = container.querySelector<HTMLElement>("[data-composer-bar]");
  const leftGroup = bar?.querySelector<HTMLElement>("[data-composer-bar-left]");
  assert.ok(leftGroup, "shrinkLeft wraps left controls in [data-composer-bar-left]");
  const effortBtn = leftGroup.querySelector<HTMLElement>('[aria-label="effort"]');
  const summaryWrap = leftGroup.querySelector<HTMLElement>("[data-composer-narrow-summary]");
  const summaryBtn = summaryWrap?.querySelector<HTMLElement>("[data-tray-summary]");
  assert.ok(effortBtn && summaryWrap && summaryBtn, "effort and narrow summary chip both render inside [data-composer-bar-left]");
  assert.match(summaryWrap.className, /@\[40rem\]\/tray:hidden/, "toolbar summary chip hides at >= 40rem");
  assert.ok(summaryBtn.textContent?.includes("11%"), "narrow summary chip shows quota percentage");
  assert.equal(summaryBtn.getAttribute("data-signal"), "warn", "low quota retains warn signal on inline chip");
  assert.ok(effortBtn.compareDocumentPosition(summaryBtn) & Node.DOCUMENT_POSITION_FOLLOWING, "summary chip follows effort in DOM order");
  const summaryCaret = summaryBtn.querySelector<SVGElement>("[data-summary-caret]");
  assert.ok(summaryCaret, "inline summary chip renders caret with container query hiding below 25rem");
  assert.match(summaryCaret.getAttribute("class") ?? "", /@max-\[25rem\]\/tray:hidden/, "inline summary chip hides caret below 25rem tray width");

  // Permission chip iconOnlyNarrow keeps full mode name in aria-label and title, danger signal for Turbo, and icon-only layout below 25rem.
  const { ComposerPermissionChip } = await import("../src/features/sessions/permission-chip.js");
  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine={LOCAL}>
        <ComposerPermissionChip
          source="agy"
          iconOnlyNarrow
          choice={{
            permissionOptions: [
              { value: "auto", label: "Auto" },
              { value: "turbo", label: "Turbo", danger: true },
            ],
            activePermission: "turbo",
            setPermission: () => undefined,
          }}
        />
      </MachineProvider>
    </QueryClientProvider>,
  );
  const turboTrigger = container.querySelector<HTMLElement>('[role="combobox"]');
  assert.ok(turboTrigger, "renders Turbo permission trigger");
  assert.equal(turboTrigger.getAttribute("data-signal"), "danger", "Turbo retains danger signal");
  assert.match(turboTrigger.getAttribute("aria-label") ?? "", /Turbo/, "aria-label keeps full mode name");
  assert.match(turboTrigger.getAttribute("title") ?? "", /Turbo/, "title keeps full mode name");
  assert.match(turboTrigger.className, /@max-\[25rem\]\/tray:min-w-7\.5/, "trigger collapses to 30px square below 25rem");
  assert.match(turboTrigger.innerHTML, /@max-\[25rem\]\/tray:sr-only/, "permission text uses sr-only below 25rem so screen readers keep full label");
});
