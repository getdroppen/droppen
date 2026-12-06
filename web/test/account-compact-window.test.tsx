// A Claude account's auto-compact window in Settings › Agents & accounts:
// what a typed window means (`500k`, `500000`), the estimate shown beside it,
// and the row as it is drawn — mounted for real into a real DOM (jsdom), the
// device answering through a recording transport. Only a Claude account has
// the field; an env block that sets the variable itself greys it out; Enter
// saves the window as a number of tokens, an empty box clears it, and a box
// that says nothing usable sends nothing.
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
const { all, first } = domTree(container);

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
const { AccountsSection, COMPACT_SAVED_SUMMARY_MS } = await import("../src/features/settings/accounts-section.js");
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
  assert.equal(compactWindowShown({} as never), true, "an account from before providers is a Claude one");
  assert.equal(compactWindowSetByBlock({ envKeys: ["ANTHROPIC_BASE_URL", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"] }), true);
  assert.equal(compactWindowSetByBlock({ envKeys: ["CLAUDE_CODE_MAX_CONTEXT_TOKENS"] }), false);
  assert.equal(compactWindowSetByBlock({}), false, "an OAuth account has no block");
  assert.equal(compactWindowCappedByBlock({ envKeys: ["CLAUDE_CODE_MAX_CONTEXT_TOKENS"] }), true);
  assert.equal(compactWindowCappedByBlock({}), false);
});

// ------------------------------------------------------------ the row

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

/**
 * The device: the list above, and a PATCH answered with the account as the
 * server would store it — or, with `ignores`, as a server too old for the
 * setting answers: the account as it was. `gate` holds a PATCH's answer back
 * until it settles.
 */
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

async function mount(provider: "claude" | "codex", sent: Sent[], ignores = false, gate?: Promise<void>) {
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
    routeTree: router.createRootRoute({ component: () => <AccountsSection provider={provider} /> }),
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
const compactToggle = (id: string) => row(id)?.querySelector("[data-compact-toggle]") as HTMLButtonElement | null | undefined;
const field = (id: string) => first((n) => n.hasAttribute("data-compact-window") && !!n.querySelector(`#compact-window-${id}`));
const input = (id: string) => first((n) => n.id === `compact-window-${id}`) as HTMLInputElement | undefined;
/** The line beside the box, and the live region a warning or a failed save is said in. */
const hint = (id: string) =>
  (first((n) => n.id === `compact-window-${id}-hint`)?.textContent ?? "") + (first((n) => n.id === `compact-window-${id}-problem`)?.textContent ?? "");
const live = (id: string) => [...(field(id)?.querySelectorAll("[role=status]") ?? [])].map((n) => n.textContent ?? "").join("|");
const compactStatus = (id: string) => row(id)?.querySelector("[data-compact-status]")?.textContent ?? "";
const patches = (sent: Sent[]) => sent.filter((s) => s.method === "PATCH").map((s) => [s.path, s.body]);

async function expandCompact(id: string) {
  await until(`compact toggle for ${id}`, () => !!compactToggle(id));
  if (compactToggle(id)?.getAttribute("aria-expanded") !== "true") {
    propsOf(compactToggle(id) as never).onClick!({});
    await until(`compact field for ${id}`, () => !!input(id));
  }
}

async function type(id: string, value: string, key: "Enter" | "Escape" = "Enter") {
  propsOf(input(id)).onChange!({ target: { value } });
  await flush();
  propsOf(input(id)).onKeyDown!({ key, nativeEvent: { isComposing: false }, keyCode: key === "Enter" ? 13 : 27, preventDefault() {} });
  await flush();
}

test("every Claude account row summarizes auto-compact collapsed and reveals the full editor when expanded", async (t) => {
  const sent: Sent[] = [];
  const { root, errors } = await mount("claude", sent);
  t.after(() => root.unmount());
  await until("the rows", () => all().filter((n) => n.hasAttribute("data-compact-toggle")).length === 5);

  // Collapsed by default: concise summary per row, no repeated long explanations.
  assert.equal(all().filter((n) => n.hasAttribute("data-compact-window")).length, 0, "collapsed initially");
  assert.equal(compactToggle(PLAIN)?.getAttribute("aria-expanded"), "false");
  assert.equal(compactToggle(PLAIN)?.getAttribute("aria-controls"), `compact-panel-${PLAIN}`);
  assert.match(compactToggle(PLAIN)?.textContent ?? "", /auto-compact window.*CLI default/);
  assert.match(compactToggle(SET)?.textContent ?? "", /auto-compact window.*500k/);
  assert.match(compactToggle(OWN)?.textContent ?? "", /auto-compact window.*env block/);
  assert.match(compactToggle(CAPPED)?.textContent ?? "", /auto-compact window.*800k.*may be capped/);
  assert.match(compactToggle(OVERRIDDEN)?.textContent ?? "", /auto-compact window.*env block · 500k unused/);

  for (const id of [PLAIN, SET, OWN, CAPPED, OVERRIDDEN]) await expandCompact(id);
  assert.equal(all().filter((n) => n.hasAttribute("data-compact-window")).length, 5);
  assert.equal(compactToggle(PLAIN)?.getAttribute("aria-expanded"), "true");

  assert.equal(field(PLAIN)?.getAttribute("data-compact-window"), "default");
  assert.equal(input(PLAIN)?.value, "");
  assert.equal(input(PLAIN)?.placeholder, "CLI default");
  assert.match(hint(PLAIN), /empty: the CLI's own default/);

  assert.equal(field(SET)?.getAttribute("data-compact-window"), "set");
  assert.equal(input(SET)?.value, "500k");
  assert.match(
    hint(SET),
    /compacts at about 467,000 tokens on a 1M-context model, about 167,000 on a 200k one \(an estimate: the CLI decides\)/,
    "the estimate names the model window it assumes, and a smaller model's own",
  );

  // The block sets the variable itself, so that is what the CLI reads.
  assert.equal(field(OWN)?.getAttribute("data-compact-window"), "block");
  assert.equal(input(OWN)?.disabled, true);
  assert.equal(input(OWN)?.value, "");
  assert.equal(input(OWN)?.placeholder, "env block");
  assert.match(hint(OWN), /set by CLAUDE_CODE_AUTO_COMPACT_WINDOW in this account's environment block; change it there/);
  assert.equal(first((n) => n.nodeName === "BUTTON" && !!n.closest(`[data-compact-window]`)?.querySelector(`#compact-window-${OWN}`)), undefined, "nothing saved, nothing to clear");

  // A window saved before the block took the variable over: shown, as not in use.
  assert.equal(field(OVERRIDDEN)?.getAttribute("data-compact-window"), "block");
  assert.equal(input(OVERRIDDEN)?.disabled, true);
  assert.equal(input(OVERRIDDEN)?.value, "500k");
  assert.match(hint(OVERRIDDEN), /500k is saved but not used: CLAUDE_CODE_AUTO_COMPACT_WINDOW in this account's environment block overrides it/);

  // A declared context window caps it: said, not worked out.
  assert.equal(input(CAPPED)?.value, "800k");
  assert.match(hint(CAPPED), /compacts at about 767,000 tokens .* · CLAUDE_CODE_MAX_CONTEXT_TOKENS in the environment block caps it when smaller/);
  // The estimate is read with the box, not announced: it changes with every key.
  assert.equal(first((n) => n.id === `compact-window-${SET}-hint`)?.getAttribute("role"), null);
  assert.equal(field(SET)?.querySelectorAll("[role=status]").length, 2, "a warning or failure, and the saved note");
  assert.equal(live(SET), "|", "both empty while nothing is wrong or saved");
  assert.equal(input(SET)?.getAttribute("aria-describedby"), `compact-window-${SET}-hint compact-window-${SET}-problem`);
  assert.equal(input(SET)?.getAttribute("aria-invalid"), null);
  // Collapsing hides the editor again cleanly.
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await until("collapsed", () => !input(PLAIN));
  assert.equal(compactToggle(PLAIN)?.getAttribute("aria-expanded"), "false");
  assert.deepEqual(patches(sent), [], "drawing and toggling the rows sends nothing");
  assert.deepEqual(errors, []);
});

test("a Codex account has no field", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("codex", sent);
  t.after(() => root.unmount());
  await until("the codex row", () => /codex/.test(container.textContent ?? "") && !!first((n) => n.getAttribute("type") === "radio"));
  await flush(100);
  assert.equal(first((n) => n.hasAttribute("data-compact-window")), undefined);
  assert.equal(first((n) => n.hasAttribute("data-compact-toggle")), undefined);
});

test("Enter saves the window in tokens, an empty box clears it, and the row says when it takes effect", async (t) => {
  const sent: Sent[] = [];
  const { root, errors } = await mount("claude", sent);
  t.after(() => root.unmount());
  await expandCompact(PLAIN);
  await expandCompact(SET);

  await type(PLAIN, "500k");
  await until("the save", () => patches(sent).length === 1);
  assert.deepEqual(patches(sent)[0], [`/api/accounts/${PLAIN}`, { autoCompactWindow: 500_000 }]);
  await until("the saved row", () => field(PLAIN)?.getAttribute("data-compact-window") === "set");
  assert.equal(input(PLAIN)?.value, "500k");
  assert.match(
    field(PLAIN)?.textContent ?? "",
    /saved: new sessions use it at once; a running session restarts with its next message to use it, one with background tasks once they finish/,
  );
  assert.match(live(PLAIN), /saved: new sessions use it at once/, "said in a live region");

  await type(SET, "");
  await until("the clear", () => patches(sent).length === 2);
  assert.deepEqual(patches(sent)[1], [`/api/accounts/${SET}`, { autoCompactWindow: null }]);
  await until("the cleared row", () => field(SET)?.getAttribute("data-compact-window") === "default");

  // Typed the way it is shown: the same window, nothing to send.
  await type(PLAIN, "500000");
  await flush(60);
  assert.equal(patches(sent).length, 2, "the window it already has");
  assert.deepEqual(errors, []);
});

test("a box that says nothing usable sends nothing and says why; Escape puts the saved window back", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("claude", sent);
  t.after(() => root.unmount());
  await expandCompact(SET);

  // Typing toward a window says nothing until what is typed changes from a
  // window to not one: the warning is in the live region, the estimate never.
  propsOf(input(SET)).onChange!({ target: { value: "600k" } });
  await flush();
  assert.match(hint(SET), /compacts at about 567,000 tokens/);
  assert.equal(live(SET), "|", "a changing estimate is not announced");
  await type(SET, "50k");
  assert.match(hint(SET), /from 100k to 1M tokens/);
  assert.match(live(SET), /^from 100k to 1M tokens\|$/, "the warning is announced");
  assert.equal(first((n) => n.id === `compact-window-${SET}-problem`)?.querySelector("[data-signal=warn]") !== null, true);
  assert.equal(input(SET)?.getAttribute("aria-invalid"), "true", "the box says it holds no window");
  propsOf(input(SET)).onBlur!({});
  await type(SET, "lots");
  assert.match(hint(SET), /a number of tokens, such as 500k or 500000/);
  await flush(60);
  assert.deepEqual(patches(sent), [], "neither is sent");

  await type(SET, "lots", "Escape");
  assert.equal(input(SET)?.value, "500k");
  assert.match(hint(SET), /compacts at about 467,000 tokens/);
  assert.equal(input(SET)?.getAttribute("aria-invalid"), null);

  // A window no larger than a 200k model's: the model does not matter.
  propsOf(input(SET)).onChange!({ target: { value: "150k" } });
  await flush();
  assert.match(hint(SET), /^compacts at about 117,000 tokens \(an estimate: the CLI decides\)$/);
});

test("the box stays focusable while a save is on its way, and a second Enter sends nothing more", async (t) => {
  const sent: Sent[] = [];
  let open!: () => void;
  const gate = new Promise<void>((resolve) => (open = resolve));
  const { root } = await mount("claude", sent, false, gate);
  t.after(() => root.unmount());
  await expandCompact(PLAIN);
  await type(PLAIN, "500k");
  await until("the save to go out", () => patches(sent).length === 1);
  assert.equal(input(PLAIN)?.disabled, false, "not disabled: focus would drop to the page");
  assert.equal(input(PLAIN)?.readOnly, true);
  assert.equal(input(PLAIN)?.getAttribute("aria-busy"), "true");
  propsOf(input(PLAIN)).onKeyDown!({ key: "Enter", nativeEvent: { isComposing: false }, keyCode: 13, preventDefault() {} });
  propsOf(input(PLAIN)).onBlur!({});
  await flush(60);
  assert.equal(patches(sent).length, 1, "one save in flight at a time");
  open();
  await until("the saved row", () => field(PLAIN)?.getAttribute("data-compact-window") === "set");
  assert.equal(input(PLAIN)?.readOnly, false);
});

test("a window the env block overrides can be cleared from its row", async (t) => {
  const sent: Sent[] = [];
  const { root, errors } = await mount("claude", sent);
  t.after(() => root.unmount());
  await expandCompact(OVERRIDDEN);
  const clear = first((n) => n.nodeName === "BUTTON" && n.textContent === "clear" && !!n.parentElement?.querySelector(`#compact-window-${OVERRIDDEN}`));
  assert.ok(clear, "a clear button beside the greyed box");
  propsOf(clear).onClick!({});
  await until("the clear", () => patches(sent).length === 1);
  assert.deepEqual(patches(sent)[0], [`/api/accounts/${OVERRIDDEN}`, { autoCompactWindow: null }]);
  await until("the cleared row", () => input(OVERRIDDEN)?.value === "");
  assert.match(hint(OVERRIDDEN), /set by CLAUDE_CODE_AUTO_COMPACT_WINDOW/);
  // Nothing a session does changes: the block's value applied before and still does.
  assert.match(live(OVERRIDDEN), /cleared: this account has no window of its own; CLAUDE_CODE_AUTO_COMPACT_WINDOW in its environment block still applies/);
  assert.doesNotMatch(live(OVERRIDDEN), /saved:/);
  // The button went with the window; focus is on what applies now, not the page.
  await until("focus on the line beside the box", () => container.ownerDocument.activeElement?.id === `compact-window-${OVERRIDDEN}-hint`);
  assert.deepEqual(errors, []);
});

test("the clear button stays focusable while its save is on its way, and a second press sends nothing", async (t) => {
  const sent: Sent[] = [];
  let open!: () => void;
  const gate = new Promise<void>((resolve) => (open = resolve));
  const { root } = await mount("claude", sent, false, gate);
  t.after(() => root.unmount());
  await expandCompact(OVERRIDDEN);
  const clear = () => first((n) => n.nodeName === "BUTTON" && n.textContent === "clear" && !!n.parentElement?.querySelector(`#compact-window-${OVERRIDDEN}`)) as HTMLButtonElement | undefined;
  propsOf(clear()).onClick!({});
  await until("the clear to go out", () => patches(sent).length === 1);
  assert.equal(clear()?.disabled, false, "not disabled: focus would drop to the page");
  assert.equal(clear()?.getAttribute("aria-disabled"), "true");
  propsOf(clear()).onClick!({});
  await flush(60);
  assert.equal(patches(sent).length, 1, "one clear in flight at a time");
  open();
  await until("the cleared row", () => input(OVERRIDDEN)?.value === "");
});

test("a device too old for the setting answers without it, and the row says so instead of claiming it saved", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("claude", sent, true);
  t.after(() => root.unmount());
  await expandCompact(PLAIN);
  await type(PLAIN, "500k");
  await until("the refusal", () => /Droppen on this device is too old for this setting; update it first/.test(hint(PLAIN)));
  assert.doesNotMatch(field(PLAIN)?.textContent ?? "", /saved:/);
  assert.equal(input(PLAIN)?.value, "500k", "what was typed stays, to try again after the update");
});

test("collapsing right after typing or blurring never swallows the click and surfaces unsaved/saved status", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("claude", sent);
  t.after(() => root.unmount());
  await expandCompact(PLAIN);

  // Invalid draft: blur + immediate summary click collapses cleanly instead of ignoring
  // the click, surfaces an unsaved warning with the reason, and keeps the draft on reopen.
  propsOf(input(PLAIN)).onChange!({ target: { value: "50k" } });
  await flush();
  propsOf(input(PLAIN)).onBlur!({});
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await until("collapsed on invalid draft", () => !input(PLAIN));
  assert.equal(compactToggle(PLAIN)?.getAttribute("aria-expanded"), "false");
  assert.match(compactToggle(PLAIN)?.textContent ?? "", /unsaved/);
  assert.ok(compactToggle(PLAIN)?.querySelector('[data-signal="warn"]'));
  assert.match(compactStatus(PLAIN), /from 100k to 1M tokens/);
  assert.deepEqual(patches(sent), [], "invalid draft is not sent");

  // Reopening keeps the invalid draft and warning; Escape reverts and clears unsaved.
  await expandCompact(PLAIN);
  assert.equal(input(PLAIN)?.value, "50k");
  assert.equal(input(PLAIN)?.getAttribute("aria-invalid"), "true");
  assert.match(hint(PLAIN), /from 100k to 1M tokens/);
  propsOf(input(PLAIN)).onKeyDown!({ key: "Escape", nativeEvent: { isComposing: false }, keyCode: 27, preventDefault() {} });
  await flush();
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await until("collapsed cleanly after Escape", () => !input(PLAIN));
  assert.doesNotMatch(compactToggle(PLAIN)?.textContent ?? "", /unsaved/);

  // Valid changed draft: blur triggers save and immediate summary click collapses without
  // swallowing the click; the save completes in the row and surfaces saved feedback.
  await expandCompact(PLAIN);
  propsOf(input(PLAIN)).onChange!({ target: { value: "600k" } });
  await flush();
  propsOf(input(PLAIN)).onBlur!({});
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await until("collapsed immediately after blur", () => !input(PLAIN));
  assert.equal(compactToggle(PLAIN)?.getAttribute("aria-expanded"), "false");
  await until("saved badge shown on collapsed summary", () => /600k/.test(compactToggle(PLAIN)?.textContent ?? "") && /saved/.test(compactToggle(PLAIN)?.textContent ?? ""));
  assert.ok(compactToggle(PLAIN)?.querySelector('[data-signal="ok"]'));
  assert.match(compactStatus(PLAIN), /saved: new sessions use it at once/);
  assert.deepEqual(patches(sent), [[`/api/accounts/${PLAIN}`, { autoCompactWindow: 600_000 }]]);

  // Reopening shows the saved value without replaying the stale saved note.
  await expandCompact(PLAIN);
  assert.equal(input(PLAIN)?.value, "600k");
  assert.equal(live(PLAIN), "|", "reopening clears the stale saved note");
});

test("Escape during an in-flight save does not reset the mutation or drop saving/error feedback", async (t) => {
  const sent: Sent[] = [];
  let open!: () => void;
  const gate = new Promise<void>((resolve) => (open = resolve));
  const { root } = await mount("claude", sent, true, gate);
  t.after(() => root.unmount());
  await expandCompact(PLAIN);

  await type(PLAIN, "500k");
  await until("save in flight", () => patches(sent).length === 1);
  assert.equal(input(PLAIN)?.readOnly, true);
  assert.equal(input(PLAIN)?.getAttribute("aria-busy"), "true");

  // Pressing Escape while saving must leave the mutation attached and keep the box read-only.
  propsOf(input(PLAIN)).onKeyDown!({ key: "Escape", nativeEvent: { isComposing: false }, keyCode: 27, preventDefault() {} });
  await flush();
  assert.equal(input(PLAIN)?.readOnly, true, "still readOnly while save is in flight");
  assert.equal(input(PLAIN)?.getAttribute("aria-busy"), "true");
  assert.equal(input(PLAIN)?.value, "500k");

  // Trying to edit or submit again while in flight sends nothing more.
  propsOf(input(PLAIN)).onChange!({ target: { value: "600k" } });
  propsOf(input(PLAIN)).onKeyDown!({ key: "Enter", nativeEvent: { isComposing: false }, keyCode: 13, preventDefault() {} });
  await flush();
  assert.equal(patches(sent).length, 1, "no duplicate save launched");

  // Collapsing still displays saving…, and when the old-device refusal arrives, save failed appears.
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await until("collapsed while saving", () => !input(PLAIN));
  assert.match(compactToggle(PLAIN)?.textContent ?? "", /saving…/);
  open();
  await until("save failed surfaced after in-flight refusal", () => /save failed/.test(compactToggle(PLAIN)?.textContent ?? ""));
  assert.ok(compactToggle(PLAIN)?.querySelector('[data-signal="failed"]'));
  assert.match(compactStatus(PLAIN), /Droppen on this device is too old for this setting; update it first/);
});

test("collapsed saved badge clears after a short delay while expanded saved note persists", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("claude", sent);
  t.after(() => {
    t.mock.timers.reset();
    root.unmount();
  });
  await expandCompact(PLAIN);
  await type(PLAIN, "600k");
  await until("expanded saved note", () => /saved: new sessions use it at once/.test(live(PLAIN)));

  const drain = async () => {
    for (let i = 0; i < 4; i++) {
      t.mock.timers.tick(0);
      await new Promise((r) => setImmediate(r));
    }
  };

  // While expanded, the saved note does not auto-clear.
  t.mock.timers.enable({ apis: ["setTimeout"] });
  t.mock.timers.tick(COMPACT_SAVED_SUMMARY_MS + 1_000);
  await drain();
  assert.match(live(PLAIN), /saved: new sessions use it at once/, "expanded saved note persists");

  // Collapsing shows the brief saved badge on the summary, then clears it after the delay.
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await drain();
  assert.equal(input(PLAIN), undefined);
  assert.match(compactToggle(PLAIN)?.textContent ?? "", /saved/);
  assert.ok(compactToggle(PLAIN)?.querySelector('[data-signal="ok"]'));

  t.mock.timers.tick(COMPACT_SAVED_SUMMARY_MS - 100);
  await drain();
  assert.match(compactToggle(PLAIN)?.textContent ?? "", /saved/, "still visible right before the delay expires");

  t.mock.timers.tick(200);
  await drain();
  assert.doesNotMatch(compactToggle(PLAIN)?.textContent ?? "", /saved/, "cleared after the short delay");
  assert.equal(compactStatus(PLAIN), "");
});

test("an old-device save refusal survives collapsing on blur+click and persists the draft on reopen", async (t) => {
  const sent: Sent[] = [];
  const { root } = await mount("claude", sent, true);
  t.after(() => root.unmount());
  await expandCompact(PLAIN);

  propsOf(input(PLAIN)).onChange!({ target: { value: "500k" } });
  await flush();
  propsOf(input(PLAIN)).onBlur!({});
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await until("collapsed immediately on old-device save", () => !input(PLAIN));
  await until("save failed surfaced on collapsed summary", () => /save failed/.test(compactToggle(PLAIN)?.textContent ?? ""));
  assert.ok(compactToggle(PLAIN)?.querySelector('[data-signal="failed"]'));
  assert.match(compactStatus(PLAIN), /Droppen on this device is too old for this setting; update it first/);

  // Reopening preserves the typed value and full refusal text; Escape clears both.
  await expandCompact(PLAIN);
  assert.equal(input(PLAIN)?.value, "500k");
  assert.match(hint(PLAIN), /Droppen on this device is too old for this setting; update it first/);
  propsOf(input(PLAIN)).onKeyDown!({ key: "Escape", nativeEvent: { isComposing: false }, keyCode: 27, preventDefault() {} });
  await flush();
  propsOf(compactToggle(PLAIN) as never).onClick!({});
  await until("collapsed cleanly after clearing refusal", () => !input(PLAIN));
  assert.doesNotMatch(compactToggle(PLAIN)?.textContent ?? "", /save failed/);
});

test("every string the field shows is translated in all three languages", () => {
  const keys = [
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
    "unsaved",
    "save failed",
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
