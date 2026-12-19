// Composer bottom-bar icons, tooltips, and accessibility labels.
//
// Pins that every bottom-bar picker and inline meter draws a uniform regular
// Phosphor icon (`aria-hidden="true"`, no `<title>`, no leaked textContent),
// switches permission shield between safe and danger states, maps each provider
// quota window duration/qualifier to the right icon, keeps `QuotaGauges`
// icon-free by default for callers such as `AccountPicker`, and disambiguates
// quota "% left" from context "% used" in tooltips and screen-reader labels.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import {
  CalendarBlankIcon,
  CalendarDotsIcon,
  ClockIcon,
  CpuIcon,
  GaugeIcon,
  ShieldCheckIcon,
  ShieldWarningIcon,
  StackIcon,
  TimerIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, createRootRoute, createRouter, RouterContextProvider } from "@tanstack/react-router";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { GlyphIcon } from "../src/components/glyph.js";
import { cliGlyph } from "../src/components/source-icon.js";
import { QuotaGauges } from "../src/features/accounts/quota-bits.js";
import type { QuotaWindow } from "../src/features/accounts/use-accounts.js";
import {
  ComposerChoiceChips,
  ComposerQuota,
  ContextRing,
  ModelSelect,
  PERMISSION_OPTIONS,
} from "../src/features/sessions/composer-controls.js";
import { TraySummaryChip } from "../src/features/sessions/composer-tray-summary.js";
import { MachineProvider } from "../src/lib/machines/context.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { mq } from "../src/lib/machines/query.js";
import i18n from "./i18n-all.js";

const router = createRouter({ routeTree: createRootRoute(), history: createMemoryHistory() });

/** Extract the inner SVG geometry of a Phosphor icon to match exact glyphs. */
function iconBody(node: React.ReactElement): string {
  const html = renderToStaticMarkup(node);
  const match = html.match(/<svg[^>]*>(.*?)<\/svg>/s);
  assert.ok(match, "expected Phosphor SVG markup");
  return match[1]!;
}

const SVG_CLAUDE_GLYPH = iconBody(<GlyphIcon glyph={cliGlyph("claude")} />);
const SVG_CPU = iconBody(<CpuIcon />);
const SVG_GAUGE = iconBody(<GaugeIcon />);
const SVG_WARNING = iconBody(<WarningIcon />);
const SVG_SHIELD_CHECK = iconBody(<ShieldCheckIcon />);
const SVG_SHIELD_WARNING = iconBody(<ShieldWarningIcon />);
const SVG_CLOCK = iconBody(<ClockIcon />);
const SVG_CALENDAR_BLANK = iconBody(<CalendarBlankIcon />);
const SVG_CALENDAR_DOTS = iconBody(<CalendarDotsIcon />);
const SVG_TIMER = iconBody(<TimerIcon />);
const SVG_STACK = iconBody(<StackIcon />);

function draw(node: React.ReactElement, client?: QueryClient): string {
  const inner = (
    <RouterContextProvider router={router}>
      <I18nextProvider i18n={i18n}>{node}</I18nextProvider>
    </RouterContextProvider>
  );
  return renderToStaticMarkup(
    client ? (
      <QueryClientProvider client={client}>
        <MachineProvider machine={LOCAL}>{inner}</MachineProvider>
      </QueryClientProvider>
    ) : (
      inner
    ),
  );
}

/** Extract the opening tag and inner HTML of a button matching `aria-label`. */
function buttonByAriaLabel(html: string, ariaLabel: string): { attrs: string; inner: string } {
  const escaped = ariaLabel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const re = new RegExp(`<button([^>]*aria-label="${escaped}"[^>]*)>(.*?)<\\/button>`, "s");
  const match = html.match(re);
  assert.ok(match, `expected button with aria-label="${ariaLabel}" in:\n${html}`);
  return { attrs: match[1]!, inner: match[2]! };
}

function visibleText(innerHtml: string): string {
  return innerHtml.replace(/<svg.*?<\/svg>/gs, "").replace(/<[^>]+>/g, "");
}

function win(over: Partial<QuotaWindow> = {}): QuotaWindow {
  return {
    label: "5h",
    usedPercent: 43,
    remainingPercent: 57,
    windowMinutes: 300,
    resetsAt: new Date(Date.now() + 2 * 60 * 60_000).toISOString(),
    ...over,
  };
}

function makeChoice(permission: string, extra: Record<string, unknown> = {}) {
  const model = {
    id: "claude-opus-5-5",
    label: null,
    efforts: ["low", "medium", "high", "xhigh"],
    defaultEffort: "xhigh",
  };
  return {
    models: [model],
    activeModel: model,
    customModel: null,
    effortOptions: ["low", "medium", "high", "xhigh"],
    activeEffort: "xhigh",
    modelsAreFallback: false,
    modelsHidden: 0,
    pickModel: () => {},
    setEffort: () => {},
    permissionOptions: PERMISSION_OPTIONS.claude.map((p) => ({ value: p, label: p })),
    activePermission: permission,
    setPermission: () => {},
    ...extra,
  };
}

function spanByDataAttr(html: string, attr: string): { attrs: string; inner: string } {
  const re = new RegExp(`<span([^>]*${attr}[^>]*)>(.*?)<\\/span>`, "s");
  const match = html.match(re);
  assert.ok(match, `expected span matching ${attr} in:\n${html}`);
  return { attrs: match[1]!, inner: match[2]! };
}

test("ComposerChoiceChips renders agent/CpuIcon, 4-bar effort meter, separate raw model & effort values, accessible names, and ShieldCheckIcon/ShieldWarningIcon", async () => {
  await i18n.changeLanguage("en");

  const safeHtml = draw(<ComposerChoiceChips source="claude" choice={makeChoice("acceptEdits")} />);
  const modelBtn = buttonByAriaLabel(safeHtml, "model");
  const safePermBtn = buttonByAriaLabel(safeHtml, "permission");

  assert.match(modelBtn.attrs, /data-chip="model-effort"/, "merged model+effort chip");
  assert.match(
    modelBtn.attrs,
    /aria-description="model: claude-opus-5-5 · effort: xhigh"/,
    "accessible description names both model and effort",
  );
  assert.ok(modelBtn.inner.includes(SVG_CLAUDE_GLYPH), "CLI model+effort chip renders the CLI glyph");
  assert.ok(safePermBtn.inner.includes(SVG_SHIELD_CHECK), "safe permission chip renders ShieldCheckIcon");
  assert.ok(!safePermBtn.inner.includes(SVG_SHIELD_WARNING), "safe permission chip does not render ShieldWarningIcon");

  // 4-bar neutral effort meter is present, decorative, and lights all 4 bars for `xhigh`.
  const meterMatch = modelBtn.inner.match(/<span[^>]*data-effort-meter="xhigh"[^>]*>(.*?)<\/span>/s);
  assert.ok(meterMatch, "merged chip renders 4-bar effort meter for xhigh");
  assert.match(modelBtn.inner, /data-effort-meter="xhigh"[^>]*data-effort-level="4"/, "xhigh lights level 4");
  assert.match(modelBtn.inner, /aria-hidden="true"[^>]*data-effort-meter="xhigh"/, "effort meter is aria-hidden");
  assert.equal((modelBtn.inner.match(/data-bar-lit="true"/g) ?? []).length, 4, "4 lit bars for xhigh");

  // Model, effort, and permission visible values are verified separately (never concatenated).
  const modelSpan = spanByDataAttr(modelBtn.inner, 'data-model-value=""');
  const effortSpan = spanByDataAttr(modelBtn.inner, 'data-effort-value=""');
  const effortShortSpan = spanByDataAttr(modelBtn.inner, 'data-effort-short=""');
  assert.equal(visibleText(modelSpan.inner), "claude-opus-5-5", "model visible text stays exact");
  assert.equal(visibleText(effortSpan.inner), "xhigh", "effort visible text stays exact");
  assert.equal(visibleText(effortShortSpan.inner), "XH", "mobile short effort label distinguishes xhigh");
  assert.match(effortShortSpan.attrs, /aria-hidden="true"/, "mobile short effort label does not duplicate screen-reader text");
  assert.equal(visibleText(safePermBtn.inner), "acceptEdits", "permission visible text stays exact");

  // ACP source falls back to CpuIcon on the merged chip.
  const acpHtml = draw(<ComposerChoiceChips source="acp" choice={makeChoice("acceptEdits")} />);
  const acpModelBtn = buttonByAriaLabel(acpHtml, "model");
  assert.ok(acpModelBtn.inner.includes(SVG_CPU), "ACP model chip renders CpuIcon");

  // Pure decorative SVGs: aria-hidden="true" and no <title>.
  for (const [name, btn] of [
    ["model+effort", modelBtn],
    ["acp model+effort", acpModelBtn],
    ["permission", safePermBtn],
  ] as const) {
    assert.doesNotMatch(btn.inner, /<title>/, `${name} chip icon has no <title>`);
    assert.match(btn.inner, /<svg[^>]*aria-hidden="true"/, `${name} chip icon is aria-hidden`);
  }

  // Narrow tray summary chip renders GaugeIcon at rest and WarningIcon on alert.
  const healthyInfo = {
    key: LOCAL,
    name: "Workstation",
    state: "online" as const,
    since: 0,
    canManage: true,
    live: "live" as const,
    path: { kind: "direct" as const, rttMs: 12 },
  };
  const summaryOkHtml = draw(
    <TraySummaryChip
      info={healthyInfo}
      summary={{ kind: "session", quota: null, checklist: null, contextTokens: 40_000, contextWindow: 200_000 }}
    />,
  );
  const summaryOkBtn = buttonByAriaLabel(summaryOkHtml, "run details");
  assert.ok(summaryOkBtn.inner.includes(SVG_GAUGE), "healthy TraySummaryChip renders GaugeIcon");
  assert.doesNotMatch(summaryOkBtn.inner, /<title>/, "TraySummaryChip icon has no <title>");
  assert.match(summaryOkBtn.inner, /<svg[^>]*aria-hidden="true"/, "TraySummaryChip icon is aria-hidden");

  const summaryWarnHtml = draw(
    <TraySummaryChip
      info={healthyInfo}
      summary={{ kind: "session", quota: null, checklist: null, contextTokens: 180_000, contextWindow: 200_000 }}
    />,
  );
  const summaryWarnBtn = buttonByAriaLabel(summaryWarnHtml, "run details");
  assert.ok(summaryWarnBtn.inner.includes(SVG_WARNING), "alerting TraySummaryChip renders WarningIcon");
  assert.match(summaryWarnBtn.attrs, /data-signal="failed"/, "high context surfaces failed signal");

  // Danger permission mode (`bypassPermissions`) swaps to ShieldWarningIcon tinted danger.
  const dangerHtml = draw(<ComposerChoiceChips source="claude" choice={makeChoice("bypassPermissions")} />);
  const dangerPermBtn = buttonByAriaLabel(dangerHtml, "permission");
  assert.match(dangerPermBtn.attrs, /data-signal="danger"/);
  assert.ok(dangerPermBtn.inner.includes(SVG_SHIELD_WARNING), "danger permission chip renders ShieldWarningIcon");
  assert.ok(!dangerPermBtn.inner.includes(SVG_SHIELD_CHECK), "danger permission chip does not render ShieldCheckIcon");
  assert.match(dangerPermBtn.inner, /<svg[^>]*class="[^"]*text-danger[^"]*"/, "danger shield icon inherits danger tone");
  assert.equal(visibleText(dangerPermBtn.inner), "bypassPermissions");

  // ACP Turbo danger mode also swaps to ShieldWarningIcon.
  const turboChoice = {
    ...makeChoice("turbo"),
    permissionOptions: [
      { value: "default", label: "Default" },
      { value: "turbo", label: "turbo", danger: true },
    ],
  };
  const turboHtml = draw(<ComposerChoiceChips source="acp" choice={turboChoice} />);
  const turboBtn = buttonByAriaLabel(turboHtml, "permission");
  assert.ok(turboBtn.inner.includes(SVG_SHIELD_WARNING), "Turbo permission chip renders ShieldWarningIcon");
  assert.equal(visibleText(turboBtn.inner), "Turbo");
});

test("ModelSelect draws CpuIcon only in ghost composer mode, not bordered form mode", async () => {
  await i18n.changeLanguage("en");
  const models = [{ id: "opus", label: null, efforts: ["low"], defaultEffort: "low" }];
  const ghostHtml = draw(<ModelSelect ghost models={models} value="opus" customId={null} onChange={() => {}} />);
  const fieldHtml = draw(<ModelSelect models={models} value="opus" customId={null} onChange={() => {}} />);
  assert.ok(ghostHtml.includes(SVG_CPU), "ghost ModelSelect renders CpuIcon");
  assert.ok(!fieldHtml.includes(SVG_CPU), "form field ModelSelect omits CpuIcon");
});

test("QuotaGauges defaults to icon-free, maps multi-provider windows to distinct icons when showIcons is true, and labels tooltips as left", async () => {
  const future = new Date(Date.now() + 4 * 24 * 60 * 60_000).toISOString();
  const windows: QuotaWindow[] = [
    win({ label: "5h", windowMinutes: 300, usedPercent: 43, remainingPercent: 57, resetsAt: future }),
    win({ label: "weekly", windowMinutes: 10080, usedPercent: 0, remainingPercent: 100, resetsAt: future }),
    win({ label: "weekly (Opus)", windowMinutes: 10080, usedPercent: 25, remainingPercent: 75, resetsAt: future }),
    win({ label: "window", windowMinutes: 0, usedPercent: 10, remainingPercent: 90, resetsAt: future }),
  ];

  await i18n.changeLanguage("en");
  const defaultHtml = draw(<QuotaGauges windows={windows} />);
  assert.doesNotMatch(defaultHtml, /<svg/, "default QuotaGauges omits icons for AccountPicker compatibility");
  assert.match(defaultHtml, /title="5h: 57% left"/);
  assert.match(defaultHtml, /title="weekly: 100% left"/);

  const iconHtml = draw(<QuotaGauges windows={windows} showIcons />);
  assert.ok(iconHtml.includes(SVG_CLOCK), "short window (<1440m) renders ClockIcon");
  assert.ok(iconHtml.includes(SVG_CALENDAR_BLANK), "weekly window (>=1440m) renders CalendarBlankIcon");
  assert.ok(iconHtml.includes(SVG_CALENDAR_DOTS), "model-scoped weekly window renders CalendarDotsIcon");
  assert.ok(iconHtml.includes(SVG_TIMER), "unknown-duration window (<=0m) renders TimerIcon");
  assert.doesNotMatch(iconHtml, /<title>/, "quota SVGs have no <title>");

  // AGY 4-window layout (short + model-scoped weekly pairs)
  const agyWindows: QuotaWindow[] = [
    win({ label: "5h (Gemini)", windowMinutes: 300, usedPercent: 20, remainingPercent: 80, resetsAt: future }),
    win({ label: "weekly (Gemini)", windowMinutes: 10080, usedPercent: 15, remainingPercent: 85, resetsAt: future }),
    win({ label: "5h (Claude & GPT)", windowMinutes: 300, usedPercent: 40, remainingPercent: 60, resetsAt: future }),
    win({ label: "weekly (Claude & GPT)", windowMinutes: 10080, usedPercent: 5, remainingPercent: 95, resetsAt: future }),
  ];
  const agyHtml = draw(<QuotaGauges windows={agyWindows} showIcons />);
  assert.match(agyHtml, /title="5h \(Gemini\): 80% left"/);
  assert.match(agyHtml, /title="weekly \(Claude &amp; GPT\): 95% left"/);

  // Localized tooltips across zh-CN, zh-TW, ja
  for (const [lang, expected] of [
    ["zh-CN", "5h：剩余 57%"],
    ["zh-TW", "5h：剩餘 57%"],
    ["ja", "5h：残り 57%"],
  ] as const) {
    await i18n.changeLanguage(lang);
    const localized = draw(<QuotaGauges windows={[windows[0]!]} showIcons />);
    assert.ok(localized.includes(`title="${expected}"`), `${lang}: expected ${expected} in ${localized}`);
  }
  await i18n.changeLanguage("en");
});

test("ComposerQuota sets aria-label and renders inline window icons for Claude, Codex, and AGY", async () => {
  const future = new Date(Date.now() + 4 * 24 * 60 * 60_000).toISOString();
  const now = new Date().toISOString();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  client.setQueryData(mq(LOCAL, "quota"), {
    accounts: [
      {
        id: "local-claude",
        label: "Local Claude",
        provider: "claude",
        kind: "local",
        usageEnabled: true,
        updatedAt: now,
        source: "session",
        windows: [
          win({ label: "5h", windowMinutes: 300, usedPercent: 43, remainingPercent: 57, resetsAt: future }),
          win({ label: "weekly", windowMinutes: 10080, usedPercent: 0, remainingPercent: 100, resetsAt: future }),
        ],
      },
      {
        id: "local-codex",
        label: "Local Codex",
        provider: "codex",
        kind: "local",
        usageEnabled: true,
        blocked: false,
        updatedAt: now,
        source: "app_server",
        windows: [
          win({ label: "5h", windowMinutes: 300, usedPercent: 20, remainingPercent: 80, resetsAt: future }),
          win({ label: "daily", windowMinutes: 1440, usedPercent: 10, remainingPercent: 90, resetsAt: future }),
        ],
      },
      {
        id: "local-agy",
        label: "Local AGY",
        provider: "agy",
        kind: "local",
        usageEnabled: true,
        updatedAt: now,
        windows: [
          win({ label: "5h (Gemini)", windowMinutes: 300, usedPercent: 30, remainingPercent: 70, resetsAt: future }),
          win({ label: "weekly (Gemini)", windowMinutes: 10080, usedPercent: 10, remainingPercent: 90, resetsAt: future }),
        ],
      },
    ],
  });

  await i18n.changeLanguage("en");
  const claudeHtml = draw(<ComposerQuota source="claude" />, client);
  const claudeBtn = buttonByAriaLabel(claudeHtml, "subscription quota: 5h: 57% left, weekly: 100% left");
  assert.ok(claudeBtn.inner.includes(SVG_CLOCK), "Claude ComposerQuota shows ClockIcon for 5h");
  assert.ok(claudeBtn.inner.includes(SVG_CALENDAR_BLANK), "Claude ComposerQuota shows CalendarBlankIcon for weekly");
  assert.match(claudeBtn.inner, /title="5h: 57% left"/);
  assert.match(claudeBtn.inner, /title="weekly: 100% left"/);

  const codexHtml = draw(<ComposerQuota source="codex" />, client);
  const codexBtn = buttonByAriaLabel(codexHtml, "subscription quota: 5h: 80% left, daily: 90% left");
  assert.ok(codexBtn.inner.includes(SVG_CLOCK));
  assert.ok(codexBtn.inner.includes(SVG_CALENDAR_BLANK));

  const agyHtml = draw(<ComposerQuota source="agy" />, client);
  const agyBtn = buttonByAriaLabel(agyHtml, "subscription quota: 5h (Gemini): 70% left, weekly (Gemini): 90% left");
  assert.ok(agyBtn.inner.includes(SVG_CLOCK));
  assert.ok(agyBtn.inner.includes(SVG_CALENDAR_DOTS));

  // Fallback with an account but no active windows preserves "no current data" in the accessible name.
  const emptyClient = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  emptyClient.setQueryData(mq(LOCAL, "quota"), {
    accounts: [{ id: "acc-1", label: "Work", provider: "claude", kind: "oauth_token", usageEnabled: true, updatedAt: null, windows: [] }],
  });
  const emptyHtml = draw(<ComposerQuota source="claude" accountId="acc-1" />, emptyClient);
  buttonByAriaLabel(emptyHtml, "subscription quota: no current data");

  await i18n.changeLanguage("zh-CN");
  const zhHtml = draw(<ComposerQuota source="claude" />, client);
  buttonByAriaLabel(zhHtml, "订阅额度: 5h：剩余 57%, weekly：剩余 100%");
  const zhEmptyHtml = draw(<ComposerQuota source="claude" accountId="acc-1" />, emptyClient);
  buttonByAriaLabel(zhEmptyHtml, "订阅额度: 暂无当前数据");
  await i18n.changeLanguage("en");
});

test("ContextRing renders StackIcon with explicit used-direction title and aria-label across all languages", async () => {
  await i18n.changeLanguage("en");
  const normal = draw(<ContextRing used={58_000} contextWindow={200_000} />);
  assert.ok(normal.includes(SVG_STACK), "ContextRing renders StackIcon");
  assert.doesNotMatch(normal, /<title>/, "ContextRing SVG has no <title>");
  assert.match(normal, /<svg[^>]*aria-hidden="true"[^>]*class="[^"]*text-faint[^"]*"/, "normal context icon stays faint");
  assert.doesNotMatch(normal, /data-signal="context"/);
  assert.match(normal, /title="context: 29% used \(58,000\/200,000\)"/);
  assert.match(normal, /aria-label="context: 29% used \(58,000\/200,000\)"/);
  assert.match(normal, /role="meter"/);
  assert.match(normal, />29%</);

  // Past 60%, icon inherits context signal colour instead of forcing text-faint.
  const warn = draw(<ContextRing used={140_000} contextWindow={200_000} />);
  assert.match(warn, /data-signal="context"/);
  assert.match(warn, /text-warn-fg/);
  assert.doesNotMatch(warn, /<svg[^>]*text-faint/, "warn context icon inherits signal colour");

  // Localized tooltips distinguish "used" from quota "left".
  for (const [lang, expected] of [
    ["zh-CN", "上下文：已用 29%（58,000/200,000）"],
    ["zh-TW", "上下文：已用 29%（58,000/200,000）"],
    ["ja", "コンテキスト：29% 使用済み（58,000/200,000）"],
  ] as const) {
    await i18n.changeLanguage(lang);
    const html = draw(<ContextRing used={58_000} contextWindow={200_000} />);
    assert.ok(html.includes(`title="${expected}"`), `${lang}: expected ${expected} in ${html}`);
    assert.ok(html.includes(`aria-label="${expected}"`), `${lang}: expected aria-label ${expected}`);
  }
  await i18n.changeLanguage("en");
});
