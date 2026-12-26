// The select every picker in the app is now (`components/ui/select.tsx`),
// driven in a real DOM: open it by pointer and by key, pick, move with the
// arrows and by typing, leave with Escape, and refuse what is disabled. The
// native `<select>` it replaced drew the system popup (a blue highlight, a
// rounded menu); what is pinned here is that ours behaves like one and draws
// the app's own floating card instead.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";

const { window, document, container } = installJsdom();
// jsdom's animation frames (and Base UI's timers) keep the loop alive: once every test has run, go.
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

// After the DOM: react-dom and Base UI look at the page as they load.
const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { SelectField } = await import("../src/components/ui/select.js");
const { ComposerChoiceChips, ComposerSelect, ModelSelect } = await import("../src/features/sessions/composer-controls.js");

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  // A popup left mounted by a test would answer the next one's queries.
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
});

async function render(node: React.ReactNode): Promise<void> {
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>));
}

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 20))));
const trigger = () => {
  const found = container.querySelector<HTMLElement>('[role="combobox"]');
  assert.ok(found, "the trigger is on the page");
  return found;
};
// Once focused, a select keeps its list mounted while closed — hidden, for
// typeahead and labels — so "the list" is the one not inside a hidden positioner.
const listbox = () =>
  [...document.querySelectorAll<HTMLElement>('[role="listbox"]')].find((l) => !l.closest("[hidden]")) ?? null;
const options = () => [...(listbox()?.querySelectorAll<HTMLElement>('[role="option"]') ?? [])];
const option = (text: string) => {
  const found = options().find((o) => o.textContent === text);
  assert.ok(found, `an option says ${text}`);
  return found;
};
const highlighted = () => options().find((o) => o.hasAttribute("data-highlighted"))?.textContent;

/** A mouse press and release on `el`, as a browser sends them. */
async function press(el: HTMLElement, pointerType = "mouse"): Promise<void> {
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType, button: 0 }));
    el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType, button: 0 }));
    el.dispatchEvent(new MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
}

/** Move the mouse onto an option and click it. */
async function pick(el: HTMLElement): Promise<void> {
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerenter", { bubbles: false, pointerType: "mouse" }));
    el.dispatchEvent(new MouseEvent("mousemove", { bubbles: true, movementX: 1, movementY: 1 } as MouseEventInit));
  });
  await press(el);
}

/** A key pressed on whatever has focus. */
async function key(name: string): Promise<void> {
  const target = (document.activeElement as HTMLElement | null) ?? document.body;
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true }));
  });
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent("keyup", { key: name, bubbles: true, cancelable: true }));
  });
  await settle();
}

const EFFORTS = ["low", "medium", "high", "xhigh", "max"].map((v) => ({ value: v, label: v }));

/** A field whose value lives in state, as every caller keeps it. */
function Field({ initial = "xhigh", onPick = () => {}, disabled = false, options = EFFORTS }: {
  initial?: string;
  onPick?: (v: string) => void;
  disabled?: boolean;
  options?: { value: string; label: string; disabled?: boolean }[];
}) {
  const [value, setValue] = React.useState(initial);
  return (
    <SelectField
      aria-label="effort"
      value={value}
      options={options}
      disabled={disabled}
      onValueChange={(v) => {
        setValue(v);
        onPick(v);
      }}
    />
  );
}

test("closed, it is a labelled combobox that says the chosen label, and no list is on the page", async () => {
  await render(<Field />);
  const t = trigger();
  assert.equal(t.tagName, "BUTTON");
  assert.equal(t.getAttribute("aria-label"), "effort", "the name a screen reader reads");
  assert.equal(t.getAttribute("aria-expanded"), "false");
  assert.equal(t.getAttribute("aria-haspopup"), "listbox");
  assert.match(t.textContent ?? "", /^xhigh$/);
  assert.equal(listbox(), null);
  assert.equal(container.querySelector("select"), null, "no native select underneath");
});

test("a press opens the list on the floating card: every option, the chosen one checked in ink, nothing blue", async () => {
  await render(<Field />);
  await press(trigger());
  const list = listbox();
  assert.ok(list, "the list is open");
  assert.equal(trigger().getAttribute("aria-expanded"), "true");
  assert.deepEqual(options().map((o) => o.textContent), ["low", "medium", "high", "xhigh", "max"]);
  const chosen = option("xhigh");
  assert.equal(chosen.getAttribute("aria-selected"), "true");
  assert.ok(chosen.hasAttribute("data-selected"));
  assert.ok(chosen.querySelector("svg"), "the ink check");
  assert.equal(option("low").getAttribute("aria-selected"), "false");
  const sheet = list.closest<HTMLElement>("[class*='border-border-pop']") ?? list;
  assert.match(sheet.className, /border-border-pop/, "a hairline frame");
  assert.match(sheet.className, /\bbg-pop\b/);
  assert.match(sheet.className, /\brounded-md\b/);
  assert.match(sheet.className, /\bshadow-popover\b/);
  for (const el of [sheet, ...options()]) assert.doesNotMatch(el.className, /blue|accent/, "no system blue");
  for (const el of options()) {
    assert.match(el.className, /\brounded-sm\b/, "each row a 4px card of its own");
    assert.doesNotMatch(el.className, /shadow/, "the list floats, its rows do not");
  }
  assert.match(option("low").className, /data-\[highlighted\]:bg-hover/, "the highlight is an ink-tinted row");
});

test("picking an option reports it, closes the list and shows the new label", async () => {
  const picked: string[] = [];
  await render(<Field onPick={(v) => picked.push(v)} />);
  await press(trigger());
  await pick(option("medium"));
  assert.deepEqual(picked, ["medium"]);
  await settle();
  assert.equal(trigger().getAttribute("aria-expanded"), "false");
  assert.match(trigger().textContent ?? "", /^medium$/);
});

test("a finger picks with one tap, without hovering first", async () => {
  const picked: string[] = [];
  await render(<Field onPick={(v) => picked.push(v)} />);
  await press(trigger(), "touch");
  assert.ok(listbox(), "open");
  await press(option("low"), "touch");
  assert.deepEqual(picked, ["low"]);
});

test("the keyboard: arrows open and move, typing jumps, Enter picks, Escape leaves without a change", async () => {
  const picked: string[] = [];
  await render(<Field onPick={(v) => picked.push(v)} />);
  await act(async () => trigger().focus());
  await key("ArrowDown");
  assert.ok(listbox(), "ArrowDown opens the list");
  assert.equal(highlighted(), "xhigh", "on the chosen option");
  await key("ArrowDown");
  assert.equal(highlighted(), "max");
  await key("ArrowUp");
  await key("ArrowUp");
  assert.equal(highlighted(), "high");
  await key("Home");
  assert.equal(highlighted(), "low");
  // Typing searches on from the chosen option, and the same letter again cycles.
  await key("m");
  assert.equal(highlighted(), "max", "typeahead: the next option starting with m");
  await key("m");
  assert.equal(highlighted(), "medium", "and m again, the one after that");
  await key("Escape");
  assert.equal(listbox(), null, "Escape closes");
  assert.deepEqual(picked, [], "and keeps the value");
  assert.match(trigger().textContent ?? "", /^xhigh$/);

  await act(async () => trigger().focus());
  await key("ArrowDown");
  await key("ArrowUp");
  assert.equal(highlighted(), "high");
  await key("Enter");
  assert.deepEqual(picked, ["high"], "Enter picks the highlighted option");
  assert.equal(listbox(), null);
  assert.equal(document.activeElement, trigger(), "focus goes back to the trigger");
});

test("a disabled select does not open, by pointer or by key", async () => {
  await render(<Field disabled />);
  assert.ok(trigger().hasAttribute("disabled") || trigger().hasAttribute("data-disabled"));
  await press(trigger());
  assert.equal(listbox(), null);
  await act(async () => trigger().focus());
  await key("ArrowDown");
  assert.equal(listbox(), null);
});

test("a disabled option is listed but cannot be picked", async () => {
  const picked: string[] = [];
  const options = EFFORTS.map((o) => (o.value === "low" ? { ...o, disabled: true } : o));
  await render(<Field options={options} onPick={(v) => picked.push(v)} />);
  await press(trigger());
  assert.equal(option("low").getAttribute("aria-disabled"), "true");
  await pick(option("low"));
  assert.deepEqual(picked, []);
});

test("a field trigger is 32px, 12px in, 13px sans: hover darkens the border, open inks it, and the chevron turns in 150ms", async () => {
  await render(<Field />);
  const t = trigger();
  assert.match(t.className, /\bh-8\b/, "32px on a desktop");
  assert.match(t.className, /\bpx-3\b/, "12px of side padding");
  assert.match(t.className, /text-\[13px\]/, "a 13px sans value");
  assert.doesNotMatch(t.className, /font-mono/, "the value is not a machine string");
  assert.match(t.className, /hover:border-border-strong/, "hover");
  assert.match(t.className, /data-\[popup-open\]:border-fg/, "open");
  assert.match(t.className, /max-md:h-10/, "40px under a finger");
  assert.match(t.className, /\bgroup\b/, "the icon turns with its open state");
  const icon = t.querySelector("svg")?.parentElement;
  assert.ok(icon, "the chevron");
  assert.match(icon.className, /group-data-\[popup-open\]:rotate-180/);
  assert.match(icon.className, /duration-150/, "150ms");
  assert.match(icon.className, /\[&>svg\]:size-3\.5/, "14px");
});

test("a disabled field is a fixed grey box, not the whole control faded", async () => {
  await render(<Field disabled />);
  const t = trigger();
  assert.match(t.className, /disabled:bg-raised/);
  assert.match(t.className, /disabled:text-faint/);
  assert.match(t.className, /disabled:border-border/);
  assert.doesNotMatch(t.className, /disabled:opacity-40/);
});

test("the menu is 32px rows (44 touch), one hover fill, and a raised, 500-weight chosen row with a 14px check", async () => {
  await render(<Field />);
  await press(trigger());
  const list = listbox();
  assert.ok(list);
  assert.match(list.className, /max-h-\[min\(var\(--available-height\),20rem\)\]/);
  assert.match(list.className, /min-w-\[max\(var\(--anchor-width\),10rem\)\]/);
  assert.match(list.className, /max-w-\[min\(var\(--available-width\),20rem\)\]/);
  assert.match(list.className, /\bp-px\b/, "1px inside the frame on every side");
  assert.match(list.className, /popup-motion/, "the 120ms fade and 2px rise");
  assert.match(list.className, /text-\[13px\]/);
  const row = option("xhigh");
  assert.match(row.className, /\bmin-h-8\b/, "32px rows");
  assert.match(row.className, /pointer-coarse:min-h-11/, "44px under a finger");
  assert.match(row.className, /\bpx-\[11px\]/, "text 13px in from the list's edge: 1px frame, 1px padding, 11px");
  assert.match(row.className, /data-\[highlighted\]:bg-hover/, "one fill for pointer and keyboard");
  assert.match(row.className, /data-\[selected\]:bg-selected/, "the chosen row has the selection fill");
  assert.match(row.className, /data-\[selected\]:font-medium/, "and 500 weight");
  const check = row.querySelector("svg");
  assert.ok(check, "the ink check");
  assert.match(check.getAttribute("class") ?? "", /size-3\.5/, "14px");
  assert.equal(options().filter((o) => o.hasAttribute("data-selected")).length, 1, "one chosen row");
});

// jsdom has no layout, so the geometry is read from what sets it: the theme's
// radii in index.css and the 1px steps the classes name. The Chromium run of
// ui-audit measures the same rows on the page.
const THEME = readFileSync(new URL("../src/index.css", import.meta.url), "utf8");
const radius = (name: string) => {
  const found = new RegExp(`--radius-${name}:\\s*([\\d.]+)px;`).exec(THEME);
  assert.ok(found, `--radius-${name} is a px length`);
  return Number(found[1]);
};

test("the first and last rows, highlighted or chosen, sit 2px inside the list's edge on both axes, their corner its own less 2px", async () => {
  await render(<Field initial="max" />);
  await act(async () => trigger().focus());
  await key("ArrowDown");
  const list = listbox();
  assert.ok(list);
  assert.match(list.className, /\bborder\b/, "a 1px frame");
  assert.match(list.className, /\bp-px\b/, "and 1px of padding");
  assert.doesNotMatch(list.className, /(?<!scroll-)\bp[xytblr]-/, "on every side alike");
  const inset = 1 + 1;
  assert.match(list.className, /\brounded-md\b/);
  await key("Home");
  assert.equal(highlighted(), "low", "the first row is highlighted");
  const first = option("low");
  const last = option("max");
  assert.ok(last.hasAttribute("data-selected"), "the last row is the chosen one");
  for (const row of [first, last]) {
    assert.match(row.className, /\brounded-sm\b/);
    assert.doesNotMatch(row.className, /\b-?m[xytblr]?-/, "no margin moves a row off the padding");
  }
  assert.match(first.className, /data-\[highlighted\]:bg-hover/);
  assert.match(last.className, /data-\[selected\]:bg-selected/);
  assert.equal(radius("md"), radius("sm") + inset, "outer = inner + inset: 6 = 4 + 2");
});

test("an empty list says so once, in muted 13px", async () => {
  await render(<SelectField aria-label="empty" value="" options={[]} onValueChange={() => {}} />);
  await press(trigger());
  const list = listbox();
  assert.ok(list, "the list still opens");
  assert.equal(list.querySelectorAll('[role="option"]').length, 0);
  assert.equal(list.textContent, "no options");
});

test("the composer's chip keeps its look — borderless, 24px, muted mono — and still picks", async () => {
  const picked: string[] = [];
  function Chip() {
    const [value, setValue] = React.useState("xhigh");
    return (
      <div data-composer="">
        <ComposerSelect ghost label="effort" value={value} options={EFFORTS.map((o) => o.value)} onChange={(v) => { setValue(v); picked.push(v); }} />
      </div>
    );
  }
  await render(<Chip />);
  const t = trigger();
  assert.match(t.className, /\bh-6\b/);
  assert.match(t.className, /font-mono/);
  assert.match(t.className, /text-2xs/);
  assert.match(t.className, /text-muted/);
  assert.doesNotMatch(t.className, /\bborder\b/, "a chip has no frame");
  assert.equal(t.getAttribute("aria-label"), "effort");
  assert.match(t.textContent ?? "", /^xhigh$/);
  await press(t);
  await pick(option("low"));
  assert.deepEqual(picked, ["low"]);
});

test("a permission that drops the guard rails stays drawn in the danger colour, as a signal", async () => {
  await render(<ComposerSelect ghost danger label="permission" value="bypassPermissions" options={["default", "bypassPermissions"]} onChange={() => {}} />);
  const t = trigger();
  assert.equal(t.getAttribute("data-signal"), "danger");
  assert.match(t.className, /text-danger/);
  assert.match(t.className, /bg-danger\/10/);
});

test("ComposerChoiceChips renders ACP permission select with labels, hides it when empty, and works without models", async () => {
  const picked: string[] = [];
  const acpPermissions = [
    { value: "default", label: "Default" },
    { value: "accept-edits", label: "Accept edits" },
    { value: "auto", label: "Auto" },
    { value: "plan", label: "Plan" },
    { value: "bypassPermissions", label: "Bypass" },
  ];
  const baseChoice = {
    models: [] as { id: string; label: string | null; efforts: string[] | null; defaultEffort: string | null }[],
    activeModel: { id: "", label: null, efforts: [] as string[], defaultEffort: null },
    customModel: null,
    effortOptions: [] as string[],
    activeEffort: null as string | null,
    modelsAreFallback: false,
    modelsHidden: 0,
    pickModel: () => {},
    setEffort: () => {},
    permissionOptions: acpPermissions,
    activePermission: "accept-edits",
    setPermission: (v: string) => void picked.push(v),
  };

  // Models empty, permissions present: permission picker renders without a model picker.
  await render(<ComposerChoiceChips source="acp" choice={baseChoice} />);
  const comboboxes = [...container.querySelectorAll<HTMLElement>('[role="combobox"]')];
  assert.equal(comboboxes.length, 1);
  assert.equal(comboboxes[0]!.getAttribute("aria-label"), "permission");
  assert.equal(comboboxes[0]!.textContent, "Accept edits");
  assert.equal(comboboxes[0]!.getAttribute("data-signal"), null);
  await press(comboboxes[0]!);
  assert.deepEqual(
    options().map((o) => o.textContent),
    ["Default", "Accept edits", "Auto", "Plan", "Bypass"],
  );
  await pick(option("Plan"));
  assert.deepEqual(picked, ["plan"], "picking passes the mode id, not its display label");

  // Dangerous ACP mode draws with danger signal.
  await render(<ComposerChoiceChips source="acp" choice={{ ...baseChoice, activePermission: "bypassPermissions" }} />);
  const dangerTrigger = container.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  assert.equal(dangerTrigger?.getAttribute("data-signal"), "danger");

  // Both models and permissions empty: renders nothing.
  await render(<ComposerChoiceChips source="acp" choice={{ ...baseChoice, permissionOptions: [], activePermission: "" }} />);
  assert.equal(container.querySelector('[role="combobox"]'), null);

  // Models present, permissions empty: renders model picker only, no permission picker.
  const model = { id: "agent-model", label: "Agent Model", efforts: [], defaultEffort: null };
  await render(
    <ComposerChoiceChips
      source="acp"
      choice={{ ...baseChoice, models: [model], activeModel: model, permissionOptions: [], activePermission: "" }}
    />,
  );
  const onlyModel = [...container.querySelectorAll<HTMLElement>('[role="combobox"]')];
  assert.equal(onlyModel.length, 1);
  assert.equal(onlyModel[0]!.getAttribute("aria-label"), "model");
});

test("Turbo is offered last in an ACP session's permission picker, says what it does, and draws in the danger colour once picked", async () => {
  const picked: string[] = [];
  const agy = [
    { value: "default", label: "Default" },
    { value: "accept-edits", label: "Accept edits" },
    { value: "auto", label: "Auto" },
    { value: "plan", label: "Plan" },
    // As the server sends it: the page puts it in its own words.
    { value: "turbo", label: "turbo", hint: "Runs the agent with its own skip-all-permissions flag: every tool call, terminal commands included, goes ahead unasked", about: "Runs the agent with its own skip-all-permissions flag: every tool call, terminal commands included, goes ahead unasked" },
  ];
  const choice = {
    models: [] as { id: string; label: string | null; efforts: string[] | null; defaultEffort: string | null }[],
    activeModel: { id: "", label: null, efforts: [] as string[], defaultEffort: null },
    customModel: null,
    effortOptions: [] as string[],
    activeEffort: null as string | null,
    modelsAreFallback: false,
    modelsHidden: 0,
    pickModel: () => {},
    setEffort: () => {},
    permissionOptions: agy,
    activePermission: "default",
    setPermission: (v: string) => void picked.push(v),
  };
  await render(<ComposerChoiceChips source="acp" choice={choice} />);
  const safe = trigger();
  assert.equal(safe.getAttribute("data-signal"), null, "the agent's default is no danger");
  assert.equal(safe.getAttribute("title"), "permission");
  await press(safe);
  assert.deepEqual(
    options().map((o) => o.textContent),
    ["Default", "Accept edits", "Auto", "Plan", "Turborestarts agent, skips all prompts"],
  );
  const turbo = options().at(-1)!;
  assert.equal(turbo.getAttribute("title"), "restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks (dev servers, sub-agents)", "in full in the tooltip");
  const hint = turbo.querySelector<HTMLElement>("[data-option-hint]");
  assert.ok(hint, "what it does, beside its name");
  assert.match(hint.className, /text-muted/);
  assert.ok(!options().slice(0, -1).some((o) => o.querySelector("[data-option-hint]")), "the agent's modes say nothing more");
  await pick(turbo);
  assert.deepEqual(picked, ["turbo"], "the id goes back, not the words");

  await render(<ComposerChoiceChips source="acp" choice={{ ...choice, activePermission: "turbo" }} />);
  const fast = trigger();
  assert.equal(fast.textContent, "Turbo");
  assert.equal(fast.getAttribute("data-signal"), "danger", "as bypassPermissions is");
  assert.match(fast.className, /text-danger/);
  assert.match(fast.className, /bg-danger\/10/);
  assert.equal(fast.getAttribute("title"), "permission: restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks (dev servers, sub-agents)");

  // A mode the agent's own list marks as dropping the guard rails, by an id
  // this page has never heard of: the same danger style.
  const flagged = [...agy.slice(0, 4), { value: "skip-everything", label: "Skip everything", danger: true }];
  await render(<ComposerChoiceChips source="acp" choice={{ ...choice, permissionOptions: flagged, activePermission: "skip-everything" }} />);
  assert.equal(trigger().getAttribute("data-signal"), "danger");

  // The pick left Turbo but the session's process still runs with the flag
  // until the next message after the turn ends: still drawn as Turbo's danger, and said so.
  await render(<ComposerChoiceChips source="acp" choice={{ ...choice, activePermission: "default", turboStillOn: true }} />);
  const leaving = trigger();
  assert.equal(leaving.textContent, "Default");
  assert.equal(leaving.getAttribute("data-signal"), "danger");
  assert.equal(leaving.getAttribute("title"), "permission: Turbo still on — switches to Default and restarts agent on the next message after this turn ends.");

  // Picked, but the process has not restarted with the flag yet.
  await render(<ComposerChoiceChips source="acp" choice={{ ...choice, activePermission: "turbo", turboPending: true }} />);
  assert.equal(trigger().getAttribute("data-signal"), "danger");
  assert.equal(trigger().getAttribute("title"), "permission: Turbo pending — restarts agent on the next message after this turn ends.");

  // The agent would not start with its flag: said, and not as Turbo's danger.
  await render(<ComposerChoiceChips source="acp" choice={{ ...choice, activePermission: "default", turboUnavailable: true }} />);
  assert.equal(trigger().getAttribute("data-signal"), null);
  assert.equal(trigger().getAttribute("title"), "permission: Turbo unavailable: the agent would not start with its skip-all flag");
});

test("the model picker's last entry opens the box to type an id into", async () => {
  const models = ["opus", "sonnet"].map((id) => ({ id, label: null, efforts: ["low"], defaultEffort: "low" }));
  await render(<ModelSelect ghost models={models} value="opus" customId={null} onChange={() => {}} />);
  assert.equal(trigger().getAttribute("aria-label"), "model");
  await press(trigger());
  assert.deepEqual(options().map((o) => o.textContent), ["opus", "sonnet", "custom…"], "last, after every model");
  await pick(option("custom…"));
  const box = container.querySelector<HTMLInputElement>('input[aria-label="custom model id"]');
  assert.ok(box, "the box to type into");
  assert.equal(box.value, "", "empty: a listed model's name is already there");
  await settle();
  assert.equal(document.activeElement, box, "focused, even though the list handed focus back as it closed");
  assert.ok(container.querySelector('input[aria-label="custom model id"]'), "and still open");
});

test("the custom model box: the input method's Enter and Esc neither commit nor close it", async () => {
  const models = ["opus", "sonnet"].map((id) => ({ id, label: null, efforts: ["low"], defaultEffort: "low" }));
  const picked: string[] = [];
  await render(<ModelSelect ghost models={models} value="opus" customId={null} onChange={(id) => picked.push(id)} />);
  await press(trigger());
  await pick(option("custom…"));
  await settle();
  const box = () => container.querySelector<HTMLInputElement>('input[aria-label="custom model id"]');
  assert.ok(box(), "the box is open");
  const key = (name: string, keyCode: number) => {
    const event = new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true });
    Object.defineProperty(event, "keyCode", { value: keyCode });
    return event;
  };
  const native = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    native.call(box(), "模型-1");
    box()!.dispatchEvent(new Event("input", { bubbles: true }));
  });
  // Safari: the confirming key arrives marked 229; WebKit's other order: the composition ends, then a plain key.
  await act(async () => void box()!.dispatchEvent(key("Enter", 229)));
  assert.ok(box(), "an Enter marked 229 leaves it open");
  await act(async () => void box()!.dispatchEvent(key("Escape", 229)));
  assert.ok(box(), "an Esc marked 229 leaves it open");
  await act(async () => {
    box()!.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "模型" }));
    box()!.dispatchEvent(key("Enter", 13));
  });
  assert.ok(box(), "the Enter just after the composition ended leaves it open");
  assert.deepEqual(picked, [], "nothing committed");
});

test("a form's leading entry comes first, and a model the list does not carry is listed, marked and checked", async () => {
  const models = ["opus", "sonnet"].map((id) => ({ id, label: null, efforts: ["low"], defaultEffort: "low" }));
  await render(
    <ModelSelect models={models} value="GLM-4.6" customId="GLM-4.6" onChange={() => {}} leading={{ value: "", label: "CLI default" }} />,
  );
  await press(trigger());
  const labels = options().map((o) => o.textContent);
  assert.equal(labels[0], "CLI default", "before the models, not after");
  assert.equal(labels.at(-1), "custom…", "the box stays last");
  assert.ok(labels.includes("GLM-4.6 · custom"));
  assert.equal(option("GLM-4.6 · custom").getAttribute("aria-selected"), "true", "the chosen one is the model itself");
});

test("an empty value picks the form's leading entry, and choosing it reports \"\"", async () => {
  const picked: string[] = [];
  function Form() {
    const [value, setValue] = React.useState("high");
    return (
      <label>
        <span>effort</span>
        <SelectField value={value} options={[{ value: "", label: "CLI default" }, ...EFFORTS]} onValueChange={(v) => { setValue(v); picked.push(v); }} />
      </label>
    );
  }
  await render(<Form />);
  assert.equal(trigger().closest("label")?.textContent?.startsWith("effort"), true, "the form's label wraps the trigger, and names it");
  await press(trigger());
  await pick(option("CLI default"));
  assert.deepEqual(picked, [""]);
  assert.match(trigger().textContent ?? "", /^CLI default$/);
});
