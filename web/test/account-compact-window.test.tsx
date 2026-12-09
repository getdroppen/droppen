// A Claude account's auto-compact window in Settings › Agents & accounts:
// what a typed window means (`500k`, `500000`), the estimate shown in the
// Advanced settings modal, and the row + modal as drawn — mounted for real
// into a real DOM (jsdom), the device answering through a recording transport.
// Only a Claude account has Advanced settings; default accounts stay uncluttered
// on the row (accessible via `⋯` → Advanced settings) while configured or
// env-locked accounts also surface a quiet clickable badge; an env block that
// sets the variable itself greys the box out; Enter or Save commits in tokens,
// an empty box clears it, and an invalid box sends nothing.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { domTree, installLiveDom, propsOf, until } from "./live-dom.js";

const container = installLiveDom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
const flush = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));
// DialogContent portals into document.body, so query across the whole body.
const { all, first } = domTree(container.ownerDocument.body);

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({ lng: "en", resources: {}, keySeparator: false, nsSeparator: false, interpolation: { escapeValue: false } });
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { AccountsSection } = await import("../src/features/settings/accounts-section.js");
const accounts = await import("../src/features/accounts/use-accounts.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { ja } = await import("../src/i18n/ja.js");
type Transport = import("../src/lib/transport/index.js").Transport;

// ------------------------------------------------------------ what a window is

test("a typed window is a number of tokens: 500k and 500000 are the same, a bare number is never thousands", () => {
  const { parseCompactWindow } = accounts;
  for (const typed of ["500k", "500K", "500000", " 500000 ", "500,000", "500_000", "0.5M", "0.5m"]) {
    assert.deepEqual(parseCompactWindow(typed), { tokens: 500_000 }, typed);
  }
  assert.deepEqual(parseCompactWindow("1M"), { tokens: 1_000_000 });
  assert.deepEqual(parseCompactWindow("100k"), { tokens: 100_000 }, "both ends are in range");
  assert.deepEqual(parseCompactWindow(""), { tokens: null }, "an empty box is no window: the CLI's default");
  assert.deepEqual(parseCompactWindow("   "), { tokens: null });
  for (const typed of ["500", "99999", "99.999k", "1000001", "1.5M", "2m"]) {
    assert.deepEqual(parseCompactWindow(typed), { issue: "range" }, typed);
  }
  for (const typed of ["abc", "500kk", "-500k", "5e5", "500 tokens", "0.0001k", "k"]) {
    assert.deepEqual(parseCompactWindow(typed), { issue: "format" }, typed);
  }
});

test("a window is shown the way it would be typed", () => {
  const { formatCompactWindow, parseCompactWindow } = accounts;
  assert.equal(formatCompactWindow(500_000), "500k");
  assert.equal(formatCompactWindow(1_000_000), "1M");
  assert.equal(formatCompactWindow(123_456), "123456");
  for (const tokens of [100_000, 467_500, 500_000, 1_000_000]) {
    assert.deepEqual(parseCompactWindow(formatCompactWindow(tokens)), { tokens }, "and reads back as itself");
  }
});

test("the estimate is the window, less the output room (at most 20k) and a 13k buffer", () => {
  const { compactTriggerAt } = accounts;
  // The CLI's own documented examples: 400K compacts at about 367K, 1M at about 967K.
  assert.equal(compactTriggerAt(400_000), 367_000);
  assert.equal(compactTriggerAt(1_000_000), 967_000);
  assert.equal(compactTriggerAt(500_000), 467_000, "the window, not a back-calculated trigger point");
  assert.equal(compactTriggerAt(500_000, 128_000), 467_000, "a larger output keeps 20k");
  assert.equal(compactTriggerAt(500_000, 8_000), 479_000, "a smaller one keeps what it is");
});

test("only a Claude account has the field, and an env block can own or cap it", () => {
  const { compactWindowShown, compactWindowSetByBlock, compactWindowCappedByBlock } = accounts;
  assert.equal(compactWindowShown({ provider: "claude" }), true);
  assert.equal(compactWindowShown({ provider: "codex" }), false);
  assert.equal(compactWindowShown({ provider: "agy" }), false);
  assert.equal(compactWindowShown({} as never), true, "an account from before providers is a Claude one");
  assert.equal(compactWindowSetByBlock({ envKeys: ["ANTHROPIC_BASE_URL", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"] }), true);
  assert.equal(compactWindowSetByBlock({ envKeys: ["CLAUDE_CODE_MAX_CONTEXT_TOKENS"] }), false);
  assert.equal(compactWindowSetByBlock({}), false, "an OAuth account has no block");
  assert.equal(compactWindowCappedByBlock({ envKeys: ["CLAUDE_CODE_MAX_CONTEXT_TOKENS"] }), true);
  assert.equal(compactWindowCappedByBlock({}), false);
});

// ------------------------------------------------------------ the row & modal

interface Sent {
  method: string;
  path: string;
  body: unknown;
}

const PLAIN = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const SET = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const OWN = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const CAPPED = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const CODEX = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
const OVERRIDDEN = "ffffffff-ffff-4fff-8fff-ffffffffffff";

function account(id: string, label: string, extra: Record<string, unknown> = {}) {
  return {
    id, label, kind: "oauth_token", provider: "claude", usageEnabled: false, rotation: true, rest: [],
    createdAt: "2026-10-01T00:00:00Z", updatedAt: "2026-10-01T00:00:00Z", ...extra,
  };
}
const gateway = (keys: string[]) => ({ kind: "env", rotation: false, envKeys: ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", ...keys] });
const LIST = {
  defaultAccountId: null,
  defaultCodexAccountId: null,
  local: { claude: { state: "signed_in", rest: [], isDefault: true }, codex: { state: "unknown", rest: [], isDefault: false } },
  accounts: [
    account(PLAIN, "work"),
    account(SET, "team", { autoCompactWindow: 500_000 }),
    account(OWN, "relay", gateway(["CLAUDE_CODE_AUTO_COMPACT_WINDOW"])),
    account(CAPPED, "gateway", { ...gateway(["CLAUDE_CODE_MAX_CONTEXT_TOKENS"]), autoCompactWindow: 800_000 }),
    account(OVERRIDDEN, "relay-saved", { ...gateway(["CLAUDE_CODE_AUTO_COMPACT_WINDOW"]), autoCompactWindow: 500_000 }),
    account(CODEX, "codex", { provider: "codex", kind: "env", rotation: false, envKeys: ["OPENAI_API_KEY"] }),
  ],
};

function device(sent: Sent[], ignores = false, gate?: Promise<void>): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, body });
      if (request.method === "PATCH" && url.pathname.startsWith("/api/accounts/")) {
        const id = url.pathname.slice("/api/accounts/".length);
        const { autoCompactWindow: _old, ...was } = LIST.accounts.find((a) => a.id === id) as Record<string, unknown>;
        const window = (body as { autoCompactWindow?: number | null }).autoCompactWindow;
        await gate;
        return Response.json(ignores || window === null ? was : { ...was, autoCompactWindow: window });
      }
      const answers: Record<string, unknown> = {
        "/api/accounts": LIST,
        "/api/accounts/start": { accountId: null, reason: "local", model: null, placed: true },
        "/api/stats/quota": { accounts: [], claude: null, codex: null },
        "/api/models": { models: [{ id: "fable", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" },
        "/api/composer-prefs": { defaults: {}, sessions: {} },
        "/api/settings": {},
      };
      const answer = answers[url.pathname];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

async function mount(_provider: "claude" | "codex", sent: Sent[], ignores = false, gate?: Promise<void>) {
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, device(sent, ignores, gate), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const errors: unknown[] = [];
  const root = createRoot(container as never, {
    onUncaughtError: (error) => void errors.push(error),
    onCaughtError: (error) => void errors.push(error),
  });
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const routes = router.createRouter({
    routeTree: router.createRootRoute({ component: () => <AccountsSection /> }),
    history: router.createMemoryHistory({ initialEntries: ["/settings"] }),
  });
  await routes.load();
  root.render(
    <QueryClientProvider client={queries}>
      <MachineProvider machine={LOCAL}>
        <router.RouterProvider router={routes} />
      </MachineProvider>
    </QueryClientProvider>,
  );
  await flush();
  return { root, errors };
}

const row = (id: string) => first((n) => n.getAttribute("data-account-row") === id);
const compactTrigger = (id: string) => row(id)?.querySelector("[data-compact-trigger]") as HTMLButtonElement | null | undefined;
const modal = (id: string) => first((n) => n.getAttribute("data-account-advanced") === id);
const field = (id: string) => first((n) => n.hasAttribute("data-compact-window") && !!n.querySelector(`#compact-window-${id}`));
const input = (id: string) => first((n) => n.id === `compact-window-${id}`) as HTMLInputElement | undefined;
const preset = (value: string) => first((n) => n.getAttribute("data-compact-preset") === value) as HTMLButtonElement | undefined;
const saveButton = (id: string) =>
  first((n) => n.nodeName === "BUTTON" && (n.textContent === "save" || n.textContent === "saving…") && !!n.closest(`[data-account-advanced="${id}"]`)) as
    | HTMLButtonElement
    | undefined;
const closeButton = (id: string) =>
  first((n) => n.nodeName === "BUTTON" && (n.textContent === "close" || n.textContent === "cancel") && !!n.closest(`[data-account-advanced="${id}"]`)) as
    | HTMLButtonElement
    | undefined;
/** The estimate line and the live region for warnings / save errors. */
const hint = (id: string) =>
  (first((n) => n.id === `compact-window-${id}-hint`)?.textContent ?? "") + (first((n) => n.id === `compact-window-${id}-problem`)?.textContent ?? "");
const live = (id: string) => [...(field(id)?.querySelectorAll("[role=status]") ?? [])].map((n) => n.textContent ?? "").join("|");
const patches = (sent: Sent[]) => sent.filter((s) => s.method === "PATCH").map((s) => [s.path, s.body]);

async function openRowMenu(id: string) {
  await until(`row menu button for ${id}`, () => !!first((n) => n.getAttribute("data-testid") === `actions-account-${id}`));
  const trigger = first((n) => n.getAttribute("data-testid") === `actions-account-${id}`) as HTMLButtonElement;
  trigger.click();
  await until(`row menu popup for ${id}`, () => !!first((n) => n.getAttribute("data-testid") === `actions-menu-account-${id}`));
}

async function openAdvanced(id: string) {
  await until(`row ${id}`, () => !!row(id));
  const badge = compactTrigger(id);
  if (badge) {
    propsOf(badge as never).onClick!({});
  } else {
    await openRowMenu(id);
    const item = first((n) => n.getAttribute("data-testid") === `advanced-${id}`) as HTMLElement | undefined;
    assert.ok(item, `advanced settings menu item for ${id}`);
    item.click();
  }
  await until(`advanced modal for ${id}`, () => !!modal(id) && !!input(id));
}

async function closeAdvanced(id: string) {
  const btn = closeButton(id);
  assert.ok(btn, "close/cancel button in advanced modal");
  propsOf(btn as never).onClick!({});
  await until(`modal closed for ${id}`, () => !modal(id));
}

async function type(id: string, value: string, key: "Enter" | "Escape" = "Enter") {
  propsOf(input(id)).onChange!({ target: { value } });
  await flush();
  propsOf(input(id)).onKeyDown!({
    key,
    nativeEvent: { isComposing: false },
    keyCode: key === "Enter" ? 13 : 27,
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();
}

test("configured/env-locked Claude rows show a quiet badge, default rows stay clean, and the Advanced modal renders all 5 states", async (t) => {
  const sent: Sent[] = [];
  const { root, errors } = await mount("claude", sent);
  t.after(() => root.unmount());
  await until("the rows", () => !!row(PLAIN) && !!row(OVERRIDDEN));

  // No inline compact editor exists in the list.
  assert.equal(all().filter((n) => n.hasAttribute("data-compact-window")).length, 0, "no inline editor in rows");
  // Env accounts do not print their raw env variable names on the row.
  assert.doesNotMatch(row(OWN)?.textContent ?? "", /ANTHROPIC_AUTH_TOKEN|ANTHROPIC_BASE_URL|CLAUDE_CODE_AUTO_COMPACT_WINDOW/);
  assert.doesNotMatch(row(CODEX)?.textContent ?? "", /OPENAI_API_KEY/);
  // Default Claude account stays uncluttered (no row badge).
  assert.equal(compactTrigger(PLAIN), null, "default account has no inline compact badge");
  // Configured and env-locked accounts surface concise clickable badges.
  assert.match(compactTrigger(SET)?.textContent ?? "", /auto-compact window.*500k/);
  assert.match(compactTrigger(OWN)?.textContent ?? "", /auto-compact window.*env block/);
  assert.match(compactTrigger(CAPPED)?.textContent ?? "", /auto-compact window.*800k.*may be capped/);
  assert.match(compactTrigger(OVERRIDDEN)?.textContent ?? "", /auto-compact window.*env block · 500k unused/);

  // 1) Default Claude account via `⋯` → Advanced settings
  await openAdvanced(PLAIN);
  assert.equal(field(PLAIN)?.getAttribute("data-compact-window"), "default");
  assert.equal(input(PLAIN)?.value, "");
  assert.equal(input(PLAIN)?.placeholder, "CLI default");
  assert.match(hint(PLAIN), /empty: the CLI's own default/);
  assert.equal(preset("default")?.getAttribute("aria-pressed"), "true");
  assert.equal(saveButton(PLAIN)?.disabled, true, "nothing changed yet");
  await closeAdvanced(PLAIN);

  // 2) Explicitly set account
  await openAdvanced(SET);
  assert.equal(field(SET)?.getAttribute("data-compact-window"), "set");
  assert.equal(input(SET)?.value, "500k");
  assert.equal(preset("500k")?.getAttribute("aria-pressed"), "true");
  assert.match(
    hint(SET),
    /compacts at about 467,000 tokens on a 1M-context model, about 167,000 on a 200k one \(an estimate: the CLI decides\)/,
    "the estimate names the model window it assumes, and a smaller model's own",
  );
  // The estimate is read with the box, not announced: it changes with every key.
  assert.equal(first((n) => n.id === `compact-window-${SET}-hint`)?.getAttribute("role"), null);
  assert.equal(field(SET)?.querySelectorAll("[role=status]").length, 2, "a warning or failure, and the saved note");
  assert.equal(live(SET), "|", "both empty while nothing is wrong or saved");
  assert.equal(input(SET)?.getAttribute("aria-describedby"), `compact-window-${SET}-hint compact-window-${SET}-problem`);
  assert.equal(input(SET)?.getAttribute("aria-invalid"), null);
  await closeAdvanced(SET);

  // 3) Env block sets the variable itself
  await openAdvanced(OWN);
  assert.equal(field(OWN)?.getAttribute("data-compact-window"), "block");
  assert.equal(input(OWN)?.disabled, true);
  assert.equal(input(OWN)?.value, "");
  assert.equal(input(OWN)?.placeholder, "env block");
  assert.match(hint(OWN), /set by CLAUDE_CODE_AUTO_COMPACT_WINDOW in this account's environment block; change it there/);
  assert.equal(
    first((n) => n.nodeName === "BUTTON" && n.textContent === "clear" && !!n.closest(`[data-compact-window]`)),
    undefined,
    "nothing saved, nothing to clear",
  );
  assert.equal(saveButton(OWN), undefined, "no Save button when env block owns it");
  await closeAdvanced(OWN);

  // 4) Saved window overridden by env block
  await openAdvanced(OVERRIDDEN);
  assert.equal(field(OVERRIDDEN)?.getAttribute("data-compact-window"), "block");
  assert.equal(input(OVERRIDDEN)?.disabled, true);
  assert.equal(input(OVERRIDDEN)?.value, "500k");
  assert.match(hint(OVERRIDDEN), /500k is saved but not used: CLAUDE_CODE_AUTO_COMPACT_WINDOW in this account's environment block overrides it/);
  await closeAdvanced(OVERRIDDEN);

  // 5) Capped by CLAUDE_CODE_MAX_CONTEXT_TOKENS
  await openAdvanced(CAPPED);
  assert.equal(input(CAPPED)?.value, "800k");
  assert.match(hint(CAPPED), /compacts at about 767,000 tokens .* · CLAUDE_CODE_MAX_CONTEXT_TOKENS in the environment block caps it when smaller/);
  await closeAdvanced(CAPPED);

  assert.deepEqual(patches(sent), [], "inspecting the modals sends nothing");
  assert.deepEqual(errors, []);
});

test("a Codex account has no compact badge and no advanced settings menu item", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("codex", sent);
  t.after(() => root.unmount());
  await until("the codex row", () => !!row(CODEX));
  await flush(100);
  assert.equal(row(CODEX)?.getAttribute("data-provider"), "codex");
  assert.equal(row(CODEX)?.querySelector("[data-compact-window]"), null);
  assert.equal(row(CODEX)?.querySelector("[data-compact-trigger]"), null);
  await openRowMenu(CODEX);
  assert.equal(first((n) => n.getAttribute("data-testid") === `advanced-${CODEX}`), undefined);
});

test("presets, Save, and Enter save the window in tokens, an empty box clears it, and the modal says when it takes effect", async (t) => {
  const sent: Sent[] = [];
  const { root, errors } = await mount("claude", sent);
  t.after(() => root.unmount());

  // Use preset + Save button on PLAIN
  await openAdvanced(PLAIN);
  propsOf(preset("500k") as never).onClick!({});
  await flush();
  assert.equal(input(PLAIN)?.value, "500k");
  assert.equal(saveButton(PLAIN)?.disabled, false);
  propsOf(saveButton(PLAIN) as never).onClick!({});
  await until("the save", () => patches(sent).length === 1);
  assert.deepEqual(patches(sent)[0], [`/api/accounts/${PLAIN}`, { autoCompactWindow: 500_000 }]);
  await until("the saved state", () => field(PLAIN)?.getAttribute("data-compact-window") === "set");
  assert.equal(input(PLAIN)?.value, "500k");
  assert.match(
    field(PLAIN)?.textContent ?? "",
    /saved: new sessions use it at once; a running session restarts with its next message to use it, one with background tasks once they finish/,
  );
  assert.match(live(PLAIN), /saved: new sessions use it at once/, "said in a live region");

  // Typed the way it is shown: the same window, nothing to send.
  await type(PLAIN, "500000");
  await flush(60);
  assert.equal(patches(sent).length, 1, "the window it already has");
  await closeAdvanced(PLAIN);

  // Now PLAIN shows its badge on the row!
  assert.match(compactTrigger(PLAIN)?.textContent ?? "", /auto-compact window.*500k/);

  // Clear SET via Enter on empty input
  await openAdvanced(SET);
  await type(SET, "");
  await until("the clear", () => patches(sent).length === 2);
  assert.deepEqual(patches(sent)[1], [`/api/accounts/${SET}`, { autoCompactWindow: null }]);
  await until("the cleared state", () => field(SET)?.getAttribute("data-compact-window") === "default");
  await closeAdvanced(SET);
  assert.equal(compactTrigger(SET), null, "cleared account hides the row badge");
  assert.deepEqual(errors, []);
});

test("an invalid box disables Save, sends nothing and says why; Escape reverts the draft without closing the modal", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("claude", sent);
  t.after(() => root.unmount());
  await openAdvanced(SET);

  // Typing toward a window says nothing in live region until invalid.
  propsOf(input(SET)).onChange!({ target: { value: "600k" } });
  await flush();
  assert.match(hint(SET), /compacts at about 567,000 tokens/);
  assert.equal(live(SET), "|", "a changing estimate is not announced");

  await type(SET, "50k");
  assert.match(hint(SET), /from 100k to 1M tokens/);
  assert.match(live(SET), /^from 100k to 1M tokens\|$/, "the warning is announced");
  assert.equal(first((n) => n.id === `compact-window-${SET}-problem`)?.querySelector("[data-signal=warn]") !== null, true);
  assert.equal(input(SET)?.getAttribute("aria-invalid"), "true", "the box says it holds no window");
  assert.equal(saveButton(SET)?.disabled, true, "Save disabled while invalid");

  await type(SET, "lots");
  assert.match(hint(SET), /a number of tokens, such as 500k or 500000/);
  await flush(60);
  assert.deepEqual(patches(sent), [], "neither is sent");

  // Escape puts the saved window back while keeping the modal open.
  await type(SET, "lots", "Escape");
  assert.ok(modal(SET), "modal stays open after reverting draft");
  assert.equal(input(SET)?.value, "500k");
  assert.match(hint(SET), /compacts at about 467,000 tokens/);
  assert.equal(input(SET)?.getAttribute("aria-invalid"), null);

  // A window no larger than a 200k model's: the model does not matter.
  propsOf(input(SET)).onChange!({ target: { value: "150k" } });
  await flush();
  assert.match(hint(SET), /^compacts at about 117,000 tokens \(an estimate: the CLI decides\)$/);
});

test("the box stays focusable while a save is on its way, and a second Enter or Escape does not disrupt it", async (t) => {
  const sent: Sent[] = [];
  let open!: () => void;
  const gate = new Promise<void>((resolve) => (open = resolve));
  const { root } = await mount("claude", sent, false, gate);
  t.after(() => root.unmount());
  await openAdvanced(PLAIN);
  await type(PLAIN, "500k");
  await until("the save to go out", () => patches(sent).length === 1);
  assert.equal(input(PLAIN)?.disabled, false, "not disabled: focus would drop to the page");
  assert.equal(input(PLAIN)?.readOnly, true);
  assert.equal(input(PLAIN)?.getAttribute("aria-busy"), "true");

  // Pressing Escape or Enter while saving leaves the mutation attached and sends nothing more.
  propsOf(input(PLAIN)).onKeyDown!({
    key: "Escape",
    nativeEvent: { isComposing: false },
    keyCode: 27,
    preventDefault() {},
    stopPropagation() {},
  });
  propsOf(input(PLAIN)).onKeyDown!({
    key: "Enter",
    nativeEvent: { isComposing: false },
    keyCode: 13,
    preventDefault() {},
    stopPropagation() {},
  });
  await flush(60);
  assert.equal(input(PLAIN)?.readOnly, true);
  assert.equal(input(PLAIN)?.value, "500k");
  assert.equal(patches(sent).length, 1, "one save in flight at a time");
  open();
  await until("the saved state", () => field(PLAIN)?.getAttribute("data-compact-window") === "set");
  assert.equal(input(PLAIN)?.readOnly, false);
});

test("a window the env block overrides can be cleared from the Advanced modal", async (t) => {
  const sent: Sent[] = [];
  const { root, errors } = await mount("claude", sent);
  t.after(() => root.unmount());
  await openAdvanced(OVERRIDDEN);
  const clear = first((n) => n.nodeName === "BUTTON" && n.textContent === "clear" && !!n.parentElement?.querySelector(`#compact-window-${OVERRIDDEN}`));
  assert.ok(clear, "a clear button beside the greyed box");
  propsOf(clear).onClick!({});
  await until("the clear", () => patches(sent).length === 1);
  assert.deepEqual(patches(sent)[0], [`/api/accounts/${OVERRIDDEN}`, { autoCompactWindow: null }]);
  await until("the cleared box", () => input(OVERRIDDEN)?.value === "");
  assert.match(hint(OVERRIDDEN), /set by CLAUDE_CODE_AUTO_COMPACT_WINDOW/);
  // Nothing a session does changes: the block's value applied before and still does.
  assert.match(live(OVERRIDDEN), /cleared: this account has no window of its own; CLAUDE_CODE_AUTO_COMPACT_WINDOW in its environment block still applies/);
  assert.doesNotMatch(live(OVERRIDDEN), /saved:/);
  // The button went with the window; focus is on what applies now, not the page.
  await until("focus on the line below the box", () => container.ownerDocument.activeElement?.id === `compact-window-${OVERRIDDEN}-hint`);
  assert.deepEqual(errors, []);
});

test("the clear button stays focusable while its save is on its way, and a second press sends nothing", async (t) => {
  const sent: Sent[] = [];
  let open!: () => void;
  const gate = new Promise<void>((resolve) => (open = resolve));
  const { root } = await mount("claude", sent, false, gate);
  t.after(() => root.unmount());
  await openAdvanced(OVERRIDDEN);
  const clear = () =>
    first(
      (n) =>
        n.nodeName === "BUTTON" &&
        (n.textContent === "clear" || n.textContent === "saving…") &&
        !!n.parentElement?.querySelector(`#compact-window-${OVERRIDDEN}`),
    ) as HTMLButtonElement | undefined;
  propsOf(clear()).onClick!({});
  await until("the clear to go out", () => patches(sent).length === 1);
  assert.equal(clear()?.disabled, false, "not disabled: focus would drop to the page");
  assert.equal(clear()?.getAttribute("aria-disabled"), "true");
  propsOf(clear()).onClick!({});
  await flush(60);
  assert.equal(patches(sent).length, 1, "one clear in flight at a time");
  open();
  await until("the cleared box", () => input(OVERRIDDEN)?.value === "");
});

test("a device too old for the setting answers without it, and the modal says so instead of claiming it saved", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("claude", sent, true);
  t.after(() => root.unmount());
  await openAdvanced(PLAIN);
  await type(PLAIN, "500k");
  await until("the refusal", () => /Droppen on this device is too old for this setting; update it first/.test(hint(PLAIN)));
  assert.doesNotMatch(field(PLAIN)?.textContent ?? "", /saved:/);
  assert.equal(input(PLAIN)?.value, "500k", "what was typed stays, to try again after the update");
});

test("every string the modal shows is translated in all three languages", () => {
  const keys = [
    "advanced settings",
    "auto-compact window",
    "default for new sessions",
    "{{provider}} accounts",
    "select one as the default for new sessions",
    "use {{label}} as default",
    "signed out",
    "may be capped",
    "{{window}} unused",
    "saving…",
    "saved",
    "save",
    "close",
    "cancel",
    "failed to load accounts",
    "the context size Claude Code measures automatic compaction against, for this account's sessions",
    "env block",
    "CLI default",
    "set by {{name}} in this account's environment block; change it there",
    "from 100k to 1M tokens",
    "a number of tokens, such as 500k or 500000",
    "empty: the CLI's own default",
    "compacts at about {{tokens}} tokens (an estimate: the CLI decides)",
    "compacts at about {{tokens}} tokens on a 1M-context model, about {{small}} on a 200k one (an estimate: the CLI decides)",
    "{{window}} is saved but not used: {{name}} in this account's environment block overrides it",
    "clear",
    "clear the saved window",
    "cleared: this account has no window of its own; {{name}} in its environment block still applies",
    "{{name}} in the environment block caps it when smaller",
    "saved: new sessions use it at once; a running session restarts with its next message to use it, one with background tasks once they finish",
    "Droppen on this device is too old for this setting; update it first",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": zhCN, "zh-TW": zhTW, ja }) as [string, Record<string, string>][]) {
    for (const key of keys) {
      const said = table[key];
      assert.ok(said, `${lang}: ${key}`);
      for (const variable of key.match(/\{\{\w+\}\}/g) ?? []) assert.ok(said.includes(variable), `${lang} keeps ${variable}: ${said}`);
    }
  }
});
