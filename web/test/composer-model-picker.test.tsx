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
}: {
  initialModel?: string;
  initialEffort?: string;
  disabled?: boolean;
  onPickModel?: (m: string) => void;
  onPickEffort?: (e: string) => void;
  onlyEffort?: boolean;
}) {
  const [modelId, setModelId] = React.useState(initialModel);
  const [effort, setEffort] = React.useState(initialEffort);
  const active = MODELS.find((m) => m.id === modelId) ?? MODELS[0]!;
  return (
    <ModelEffortPicker
      source="claude"
      models={onlyEffort ? [] : MODELS}
      activeModel={active}
      customId={null}
      onPickModel={(next) => {
        setModelId(next);
        onPickModel?.(next);
      }}
      effortOptions={[...FIVE_EFFORTS]}
      activeEffort={effort}
      onPickEffort={(next) => {
        setEffort(next);
        onPickEffort?.(next);
      }}
      allowCustom={!onlyEffort}
      disabled={disabled}
    />
  );
}

const trigger = () => container.querySelector<HTMLButtonElement>('[data-chip="model-effort"]')!;
const popover = () => document.querySelector<HTMLElement>("[data-composer-model-popover]");
const highlightedOption = () => popover()?.querySelector<HTMLElement>('[role="option"][data-highlighted]')?.textContent?.trim() ?? null;
const highlightedEffort = () => popover()?.querySelector<HTMLElement>('[role="radio"][data-highlighted]')?.textContent?.trim() ?? null;

test("ModelEffortPicker keyboard navigation: arrows open and move, Home/End and typeahead jump, Enter picks and restores focus, Escape cancels", async () => {
  const pickedModels: string[] = [];
  const pickedEfforts: string[] = [];
  await render(<PickerHarness onPickModel={(m) => pickedModels.push(m)} onPickEffort={(e) => pickedEfforts.push(e)} />);

  // 1. Model listbox: ArrowDown opens on active option ("Beta"), arrows/Home/End/typeahead work, Escape cancels & restores focus.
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

  // Typeahead cycles through options starting with 'b' (Beta -> Bravo).
  await key("b");
  assert.equal(highlightedOption(), "Beta", "typeahead jumps to next option starting with b");
  await key("b");
  assert.equal(highlightedOption(), "Bravo", "pressing b again cycles to Bravo");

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

  // 3. Effort radiogroup: Arrow keys, Home/End, typeahead ('m' -> max -> medium), Escape cancel, Enter commit + focus restore.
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
  assert.equal(highlightedEffort(), "medium", "effort typeahead jumps to medium");
  await key("m");
  assert.equal(highlightedEffort(), "max", "pressing m again cycles to max");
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
  assert.equal(hits.filter((p) => p.endsWith("/checklist")).length, 1, "checklist is queried once (not duplicated across wide + narrow)");

  await render(
    <QueryClientProvider client={qc}>
      <MachineProvider machine={LOCAL}>
        <SessionComposerTray source="claude" id="s-1" detail={detail} chat={false} toolTick={0} stateIn />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await settle();
  assert.equal(hits.filter((p) => p === "/api/stats/quota").length, 1, "stateIn=true enables shared quota query once");
});
