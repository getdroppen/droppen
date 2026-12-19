// Merged ModelEffortPicker keyboard navigation, narrow effort differentiation,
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
const { ModelEffortPicker, shortEffortLabel } = await import("../src/features/sessions/composer-model-picker.js");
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
  disabled = false,
  onPickModel,
  onPickEffort,
  onlyEffort = false,
  trailing,
}: {
  initialModel?: string;
  initialEffort?: string;
  disabled?: boolean;
  onPickModel?: (m: string) => void;
  onPickEffort?: (e: string) => void;
  onlyEffort?: boolean;
  trailing?: React.ReactNode;
}) {
  const [modelId, setModelId] = React.useState(initialModel);
  const [effort, setEffort] = React.useState(initialEffort);
  const active = MODELS.find((m) => m.id === modelId) ?? MODELS[0]!;
  const efforts = onlyEffort ? [...FIVE_EFFORTS] : (active.efforts ?? []);
  const resolvedEffort = efforts.includes(effort) ? effort : (active.defaultEffort ?? efforts[0] ?? null);
  return (
    <>
      <ModelEffortPicker
        source="claude"
        models={onlyEffort ? [] : MODELS}
        activeModel={active}
        customId={null}
        onPickModel={(next) => {
          setModelId(next);
          const nextModel = MODELS.find((m) => m.id === next);
          if (nextModel && nextModel.efforts && !nextModel.efforts.includes(effort)) {
            setEffort(nextModel.defaultEffort ?? nextModel.efforts[0] ?? "medium");
          }
          onPickModel?.(next);
        }}
        effortOptions={efforts}
        activeEffort={resolvedEffort}
        onPickEffort={(next) => {
          setEffort(next);
          onPickEffort?.(next);
        }}
        allowCustom={!onlyEffort}
        disabled={disabled}
      />
      {trailing}
    </>
  );
}

const trigger = () => container.querySelector<HTMLButtonElement>('[data-chip="model-effort"]')!;
const popover = () =>
  [...document.querySelectorAll<HTMLElement>("[data-composer-model-popover]")].find((p) => !p.closest("[hidden]")) ?? null;
const highlightedOption = () => popover()?.querySelector<HTMLElement>('[role="option"][data-highlighted]')?.textContent?.trim() ?? null;
const highlightedEffort = () => popover()?.querySelector<HTMLElement>('[role="radio"][data-highlighted]')?.textContent?.trim() ?? null;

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

/**
 * Simulate real Tab / Shift+Tab focus traversal through document-order tabbable
 * elements (including Base UI focus guards) without manually targeting popup internals.
 */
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

test("ModelEffortPicker keyboard navigation: arrows open and move, Home/End and typeahead jump, Enter picks and restores focus, Escape cancels", async () => {
  const pickedModels: string[] = [];
  const pickedEfforts: string[] = [];
  await render(<PickerHarness onPickModel={(m) => pickedModels.push(m)} onPickEffort={(e) => pickedEfforts.push(e)} />);

  // 1. Model listbox: ArrowDown opens on chosen option ("Beta"), arrows/Home/End work,
  //    and typeahead searches from chosen option ("Beta") with repeat cycling, multi-char prefix, and wrap.
  await act(async () => trigger().focus());
  await key("ArrowDown");
  assert.ok(popover(), "ArrowDown opens the merged popover");
  assert.equal(highlightedOption(), "Beta", "initial focus lands on the chosen model");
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

  // Fresh typeahead after Home starts after chosen "Beta" -> "Bravo", then cycles back to "Beta".
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "typeahead starts after chosen Beta and lands on Bravo");
  await key("b");
  assert.equal(highlightedOption(), "Beta", "pressing b again wraps back to Beta");

  // Multi-character prefix accumulation within reset window ("b" -> Bravo, "e" -> wraps to Beta).
  await key("Home");
  assert.equal(highlightedOption(), "Alpha");
  await key("b");
  assert.equal(highlightedOption(), "Bravo");
  await key("e");
  assert.equal(highlightedOption(), "Beta", "multi-char prefix 'be' narrows to Beta");

  // Closed wrap across end of list back to index 0 ("Alpha") after previous prefix clears.
  await key("Escape");
  await key("ArrowDown");
  await key("End");
  assert.equal(highlightedOption(), "custom…");
  await key("a");
  assert.equal(highlightedOption(), "Alpha", "typeahead wraps past end of list back to Alpha");

  await key("Escape");
  assert.equal(popover(), null, "Escape closes popover");
  assert.deepEqual(pickedModels, [], "Escape makes no selection");
  assert.equal(document.activeElement, trigger(), "focus returns to trigger after Escape");

  // 2. Enter picks the highlighted model, closes popover, and restores focus to trigger.
  await key("ArrowDown");
  await key("ArrowDown");
  assert.equal(highlightedOption(), "Bravo");
  await key("Enter");
  assert.deepEqual(pickedModels, ["bravo"], "Enter commits highlighted model");
  assert.equal(popover(), null, "Enter closes popover");
  assert.equal(document.activeElement, trigger(), "focus returns to trigger after Enter");

  // 3. Effort radiogroup (matching main select.test.tsx:195-200): chosen xhigh -> Home -> m -> max -> m -> medium,
  //    plus multi-char prefix accumulation ("m" + "e" -> medium).
  await render(<PickerHarness onlyEffort onPickEffort={(e) => pickedEfforts.push(e)} />);
  await act(async () => trigger().focus());
  await key("ArrowDown");
  assert.ok(popover(), "ArrowDown opens effort-only popover");
  assert.equal(highlightedEffort(), "xhigh", "initial focus lands on active effort rung");
  await key("ArrowRight");
  assert.equal(highlightedEffort(), "max");
  await key("ArrowLeft");
  await key("ArrowLeft");
  assert.equal(highlightedEffort(), "high");
  await key("Home");
  assert.equal(highlightedEffort(), "low");
  await key("m");
  assert.equal(highlightedEffort(), "max", "typeahead starts after chosen xhigh and lands on max");
  await key("m");
  assert.equal(highlightedEffort(), "medium", "pressing m again wraps to medium");
  await key("Home");
  await key("m");
  assert.equal(highlightedEffort(), "max");
  await key("e");
  assert.equal(highlightedEffort(), "medium", "multi-char prefix 'me' jumps to medium");
  await key("Escape");
  assert.equal(popover(), null);
  assert.deepEqual(pickedEfforts, []);
  assert.equal(document.activeElement, trigger());

  await key("ArrowDown");
  await key("ArrowLeft");
  assert.equal(highlightedEffort(), "high");
  await key("Enter");
  assert.deepEqual(pickedEfforts, ["high"], "Enter commits highlighted effort rung");
  assert.equal(popover(), null);
  assert.equal(document.activeElement, trigger());
});

test("ModelEffortPicker Tab traverses between model listbox, effort radiogroup, and outside focus without losing roving tab stops", async () => {
  await render(
    <PickerHarness
      trailing={<button type="button" data-testid="after-picker">after</button>}
    />,
  );
  await act(async () => trigger().focus());
  await settle();
  await key("ArrowDown");
  const pop = popover()!;
  assert.ok(pop, "merged popover opens");
  assert.equal(document.activeElement?.textContent?.trim(), "Beta", "initial focus lands on chosen model");

  // Real document-order Tab from model listbox lands on active effort radio ("xhigh").
  await pressTab(false);
  assert.equal(document.activeElement?.getAttribute("role"), "radio", "Tab enters effort radiogroup");
  assert.equal(document.activeElement?.textContent?.trim(), "xhigh", "Tab lands on active effort rung");

  // Base UI native effort typeahead works inside the merged popover too (xhigh -> Home -> m -> max -> m -> medium).
  await key("Home");
  assert.equal(highlightedEffort(), "low");
  await key("m");
  assert.equal(highlightedEffort(), "max");
  await key("m");
  assert.equal(highlightedEffort(), "medium");

  // Real Shift+Tab returns from effort radiogroup back into model listbox.
  await pressTab(true);
  assert.equal(document.activeElement?.getAttribute("role"), "option", "Shift+Tab returns to model listbox");
  assert.equal(document.activeElement?.textContent?.trim(), "Beta", "Shift+Tab lands on model tab stop");

  // Real Tab -> Effort -> Tab out of popover moves focus to the following external control without stealing it back.
  await pressTab(false);
  assert.equal(document.activeElement?.getAttribute("role"), "radio");
  await pressTab(false);
  const afterBtn = container.querySelector<HTMLButtonElement>('[data-testid="after-picker"]')!;
  assert.equal(document.activeElement, afterBtn, "Tab out of popover lands on following control outside");
});

test("ModelEffortPicker closed trigger typeahead commits directly for both model and effort groups", async () => {
  const pickedModels: string[] = [];
  await render(<PickerHarness initialModel="beta" onPickModel={(m) => pickedModels.push(m)} />);
  await act(async () => trigger().focus());
  await settle();
  assert.equal(popover(), null, "popover stays closed");

  await key("g");
  assert.deepEqual(pickedModels, ["gamma"], "closed trigger letter directly commits matching model");
  assert.equal(popover(), null, "popover remains closed after closed-trigger typeahead");

  await key("z");
  await key("a");
  assert.deepEqual(pickedModels, ["gamma", "alpha"], "closed trigger miss clears prefix and next letter commits");

  const pickedEfforts: string[] = [];
  await render(<PickerHarness onlyEffort initialEffort="xhigh" onPickEffort={(e) => pickedEfforts.push(e)} />);
  await act(async () => trigger().focus());
  await settle();
  assert.equal(popover(), null);

  await key("m");
  assert.deepEqual(pickedEfforts, ["max"], "closed effort trigger commits max after xhigh");
  await key("m");
  assert.deepEqual(pickedEfforts, ["max", "medium"], "pressing m again on closed effort trigger wraps to medium");
});

test("ModelEffortPicker typeahead clears prefix on miss so z then m matches instead of zm", async () => {
  await render(<PickerHarness initialModel="beta" initialEffort="xhigh" />);
  await act(async () => trigger().focus());
  await settle();
  await key("ArrowDown");
  await key("Home");
  assert.equal(highlightedOption(), "Alpha");
  await key("z");
  assert.equal(highlightedOption(), "Alpha", "miss leaves highlight unchanged");
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "prefix cleared after miss so b matches Bravo (not zb)");
  await key("Escape");

  await render(<PickerHarness onlyEffort initialEffort="xhigh" />);
  await act(async () => trigger().focus());
  await settle();
  await key("ArrowDown");
  await key("Home");
  assert.equal(highlightedEffort(), "low");
  await key("z");
  assert.equal(highlightedEffort(), "low", "effort miss leaves highlight unchanged");
  await key("m");
  assert.equal(highlightedEffort(), "max", "effort prefix cleared after miss so m matches max (not zm)");
});

test("ModelEffortPicker typeahead resets prefix after 750ms", async () => {
  await render(<PickerHarness initialModel="beta" initialEffort="xhigh" />);
  await act(async () => trigger().focus());
  await settle();
  await key("ArrowDown");
  await key("Home");
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "first b after chosen Beta jumps to Bravo");
  await act(async () => void (await new Promise((r) => setTimeout(r, 800))));
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "after 750ms reset, fresh b starts from chosen Beta -> Bravo again");
  await key("Escape");

  await render(<PickerHarness onlyEffort initialEffort="xhigh" />);
  await act(async () => trigger().focus());
  await settle();
  await key("ArrowDown");
  await key("Home");
  await key("m");
  assert.equal(highlightedEffort(), "max", "first m after chosen xhigh jumps to max");
  await act(async () => void (await new Promise((r) => setTimeout(r, 800))));
  await key("m");
  assert.equal(highlightedEffort(), "max", "after 750ms reset, fresh m starts from chosen xhigh -> max again");
});

test("ModelEffortPicker long list End and typeahead scroll focused option into view while hover preserves scroll", async () => {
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
      <ModelEffortPicker
        source="claude"
        models={longModels}
        activeModel={longModels[0]!}
        customId={null}
        onPickModel={() => {}}
        effortOptions={["low", "medium", "high"]}
        activeEffort="medium"
        onPickEffort={() => {}}
      />,
    );
    await act(async () => trigger().focus());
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

    // Keyboard typeahead ("z" -> "Zulu Final") also scrolls matched item into view.
    scrollCalls.length = 0;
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
    const secondOpt = [...popover()!.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => o.textContent?.trim() === "Model 02")!;
    await hover(secondOpt);
    assert.equal(highlightedOption(), "Model 02");
    assert.equal(document.activeElement, secondOpt);
    assert.equal(scrollCalls.length, 0, "mouse hover must not force scrollIntoView");
  } finally {
    window.HTMLElement.prototype.scrollIntoView = origScrollIntoView;
  }
});

test("ModelEffortPicker custom input blur commits without stealing focus back while Enter/Escape restore focus to trigger", async () => {
  const picked: string[] = [];
  await render(
    <PickerHarness
      onPickModel={(m) => picked.push(m)}
      trailing={<textarea data-testid="composer-body" />}
    />,
  );
  const openCustom = async () => {
    await click(trigger());
    const customOpt = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => /custom/i.test(o.textContent ?? ""));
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

  // 1. Blur onto textarea (simulating Tab or click outside): commits custom ID and leaves focus on textarea.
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

  // 2. Enter commits and restores focus to trigger.
  const input2 = await openCustom();
  await setInputValue(input2, "custom-enter-id");
  await key("Enter", input2);
  await settle();
  assert.deepEqual(picked, ["custom-blur-id", "custom-enter-id"], "Enter commits typed custom model ID");
  assert.equal(document.activeElement, trigger(), "Enter restores focus to trigger");

  // 3. Escape cancels without committing and restores focus to trigger.
  const input3 = await openCustom();
  await setInputValue(input3, "should-cancel");
  await key("Escape", input3);
  await settle();
  assert.deepEqual(picked, ["custom-blur-id", "custom-enter-id"], "Escape cancels without committing");
  assert.equal(document.activeElement, trigger(), "Escape restores focus to trigger");
});

test("ModelEffortPicker mouse hover syncs focus so Enter commits hovered item and shrinking effort list resets stale tabIndex", async () => {
  const pickedModels: string[] = [];
  const pickedEfforts: string[] = [];
  await render(<PickerHarness onPickModel={(m) => pickedModels.push(m)} onPickEffort={(e) => pickedEfforts.push(e)} />);

  // 1. Hovering a model option moves focus + highlight so Enter commits the hovered model (Gamma, not Beta).
  await act(async () => trigger().focus());
  await settle();
  await key("ArrowDown");
  const gammaOpt = [...popover()!.querySelectorAll<HTMLElement>('[role="option"]')].find((b) => b.textContent?.trim() === "Gamma")!;
  await hover(gammaOpt);
  assert.equal(highlightedOption(), "Gamma");
  assert.equal(document.activeElement, gammaOpt, "mouse hover syncs DOM focus to hovered model option");
  await key("Enter");
  assert.deepEqual(pickedModels, ["gamma"], "Enter commits the hovered model rather than the previous focus");

  // 2. Hovering an effort option syncs focus so Enter commits the hovered rung (low, not xhigh).
  await key("ArrowDown");
  const lowRadio = [...popover()!.querySelectorAll<HTMLElement>('[role="radio"]')].find((b) => b.textContent?.trim() === "low")!;
  await hover(lowRadio);
  assert.equal(highlightedEffort(), "low");
  assert.equal(document.activeElement, lowRadio, "mouse hover syncs DOM focus to hovered effort radio");
  await key("Enter");
  assert.deepEqual(pickedEfforts, ["low"], "Enter commits the hovered effort rather than the previous focus");

  // 3. Hover 5th effort rung ("max", idx 4), then mouse-click 3-effort model ("Compact") without hover-clearing:
  //    effort radiogroup shrinks to 3 items and must retain a valid tabIndex=0 (never all -1).
  await render(<PickerHarness initialModel="beta" initialEffort="xhigh" />);
  await act(async () => trigger().focus());
  await settle();
  await key("ArrowDown");
  const maxRadio = [...popover()!.querySelectorAll<HTMLElement>('[role="radio"]')].find((b) => b.textContent?.trim() === "max")!;
  await hover(maxRadio);
  assert.equal(highlightedEffort(), "max");
  const compactOpt = [...popover()!.querySelectorAll<HTMLElement>('[role="option"]')].find((b) => b.textContent?.trim() === "Compact")!;
  await click(compactOpt);
  const radios = [...popover()!.querySelectorAll<HTMLElement>('[role="radio"]')];
  assert.equal(radios.length, 3, "Compact model exposes 3 effort rungs");
  const focusableRadios = radios.filter((r) => r.tabIndex === 0);
  assert.equal(focusableRadios.length, 1, "shrinking effort list keeps exactly one tabIndex=0 radio (never all -1)");
  assert.equal(focusableRadios[0]?.textContent?.trim(), "medium", "active effort rung becomes the tab stop");
});

test("ModelEffortPicker disabled trigger does not open by pointer or keyboard", async () => {
  await render(<PickerHarness disabled />);
  await click(trigger());
  assert.equal(popover(), null);
  await act(async () => trigger().focus());
  await key("ArrowDown");
  assert.equal(popover(), null);
});

test("ModelEffortPicker distinguishes all 5 effort rungs at 390px and exposes model + effort in aria-description", async () => {
  const shortLabels = FIVE_EFFORTS.map((r) => shortEffortLabel(r));
  assert.equal(new Set(shortLabels).size, FIVE_EFFORTS.length, `all 5 short labels are unique (${shortLabels.join(", ")})`);
  for (const rung of FIVE_EFFORTS) {
    await render(<PickerHarness initialModel="alpha" initialEffort={rung} />);
    const btn = trigger();
    assert.equal(btn.getAttribute("aria-label"), "model");
    assert.equal(btn.getAttribute("aria-description"), `model: Alpha · effort: ${rung}`);
    assert.equal(btn.querySelector("[data-effort-short]")?.textContent, shortEffortLabel(rung));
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
  await click(trigger());
  const customOpt = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => /custom/i.test(o.textContent ?? ""));
  assert.ok(customOpt, "custom model option exists");
  await click(customOpt);
  const input = container.querySelector<HTMLInputElement>('input[aria-label="custom model id"]');
  assert.ok(input, "custom model input renders");
  assert.match(input.className, /\bmax-w-full\b/, "custom model input is capped to container width");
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
        <SessionComposerTray source="claude" id="s-1" detail={detail} chat={false} toolTick={0} stateIn={false} />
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
        <SessionComposerTray source="acp" id="s-1" detail={detail} chat={false} toolTick={0} stateIn />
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
        <SessionComposerTray source="claude" id="s-1" detail={detail} chat={false} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await settle();
  assert.equal(hits.filter((p) => p === "/api/stats/quota").length, 1, "stateIn=true enables shared quota query once");
  assert.ok(hits.some((p) => p === "/api/accounts/start"), "live claude with unknown account protocol exercises /api/accounts/start probe");
});
