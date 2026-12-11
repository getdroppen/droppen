// What the quota readouts draw once an account's numbers come mainly from its
// own sessions and only fall back to the /usage probe when they go quiet.
//
// The rules are pinned in `account-quota.test.ts`; what is pinned here is the
// markup: the note says where a reading came from, a window older than its
// siblings is dimmed with its age on hover, and a broken fallback probe behind
// a fresh reading neither hides the numbers nor raises the amber line.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { createMemoryHistory, createRootRoute, createRouter, RouterContextProvider } from "@tanstack/react-router";
import {
  AccountQuotaBars,
  ClaudeQuotaOverview,
  QuotaBlock,
  QuotaGauges,
  QuotaReadingNote,
  QuotaWindowRow,
} from "../src/features/accounts/quota-bits.js";
import type { AccountQuota, ClaudeQuota, QuotaWindow } from "../src/features/accounts/use-accounts.js";
import { formatResetAt, formatUntil } from "../src/lib/format.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { makeI18n } from "./render.js";

// English keys are the source strings, so an empty resource bundle renders the
// same text the untranslated UI does — and asserting on it asserts on the key.
const i18n = makeI18n({
  lng: "en",
  resources: { en: { translation: {} } }
});

// The usage lines link to Settings, and a router `Link` needs a router to build
// its href from; a bare root route in memory is enough, and nothing navigates.
const router = createRouter({ routeTree: createRootRoute(), history: createMemoryHistory() });

function draw(node: React.ReactElement): string {
  return renderToStaticMarkup(
    <RouterContextProvider router={router}>
      <I18nextProvider i18n={i18n}>{node}</I18nextProvider>
    </RouterContextProvider>,
  );
}

/** An ISO time this many minutes before now: the components date against the real clock. */
function ago(minutes: number): string {
  return new Date(Date.now() - minutes * 60_000).toISOString();
}

function win(over: Partial<QuotaWindow> = {}): QuotaWindow {
  return { label: "5h", usedPercent: 40, remainingPercent: 60, windowMinutes: 300, resetsAt: null, ...over };
}

test("the reading note says whether a Claude reading came from a session or the /usage probe", () => {
  assert.match(draw(<QuotaReadingNote updatedAt={ago(1)} source="session" />), /from sessions/);
  const probe = draw(<QuotaReadingNote updatedAt={ago(1)} source="probe" />);
  assert.match(probe, /from \/usage/);
  assert.doesNotMatch(probe, /from sessions/);
  // No source (an older server) says neither, and Codex's own labels are untouched.
  const bare = draw(<QuotaReadingNote updatedAt={ago(1)} />);
  assert.doesNotMatch(bare, /from sessions|from \/usage/);
  assert.match(draw(<QuotaReadingNote updatedAt={ago(1)} source="session_log" />), /from session logs/);
  assert.doesNotMatch(draw(<QuotaReadingNote updatedAt={ago(1)} source="app_server" />), /from /);
});

test("a window with its own stale time is dimmed and says how old it is", () => {
  const stale = draw(<QuotaWindowRow w={win({ label: "weekly", updatedAt: ago(120) })} />);
  assert.match(stale, /^<div class="opacity-50" title="read 2h ago">/);
  assert.match(stale, /60% left/, "the number is still shown, only dimmed");
});

test("a fresh or undated window is drawn as before", () => {
  for (const w of [win({ updatedAt: ago(1) }), win()]) {
    const html = draw(<QuotaWindowRow w={w} />);
    assert.doesNotMatch(html, /opacity-50/);
    assert.doesNotMatch(html, /^<div[^>]*title=/);
  }
});

test("a failed probe behind a fresh session reading shows the windows without the unavailable line", () => {
  const fresh = draw(
    <QuotaBlock title="work" windows={[win()]} current={false} usage="unavailable" updatedAt={ago(1)} source="session" />,
  );
  assert.doesNotMatch(fresh, /usage unavailable/);
  assert.match(fresh, /60% left/);
  assert.match(fresh, /from sessions/);

  const stale = draw(
    <QuotaBlock title="work" windows={[win()]} current={false} usage="unavailable" updatedAt={ago(120)} source="probe" />,
  );
  assert.match(stale, /usage unavailable/);
  assert.match(stale, /60% left/, "old numbers are still drawn, dated");
});

test("an expired /usage login behind a fresh reading stays hidden on the composer card", () => {
  const fresh = draw(
    <QuotaBlock title="work" windows={[win()]} current={false} usage="login_expired" updatedAt={ago(1)} source="session" />,
  );
  assert.doesNotMatch(fresh, /usage login expired/);
  assert.doesNotMatch(fresh, /idle-time fallback/);
  assert.doesNotMatch(fresh, /text-warn/);
  assert.match(fresh, /60% left/);
  assert.match(fresh, /from sessions/);
});

test("an expired /usage login behind an aged reading keeps today's amber line", () => {
  const stale = draw(
    <QuotaBlock title="work" windows={[win()]} current={false} usage="login_expired" updatedAt={ago(120)} source="probe" />,
  );
  assert.match(stale, /<div data-signal="warn" class="font-mono text-\[10px\] text-warn-fg">usage login expired · <a href="\/settings\?section=accounts&amp;provider=claude"/);
  assert.doesNotMatch(stale, /idle-time fallback/);
  assert.match(stale, /60% left/, "the last good numbers are still drawn, dated");
});

test("a never-enabled /usage login stays silent while session windows are fresh, and shows a faint note once stale", () => {
  const fresh = draw(
    <QuotaBlock title="work" windows={[win()]} current={false} usage="login_needed" updatedAt={ago(1)} source="session" />,
  );
  assert.doesNotMatch(fresh, /usage not enabled/);
  assert.match(fresh, /60% left/);
  assert.match(fresh, /from sessions/);

  const stale = draw(
    <QuotaBlock title="work" windows={[win()]} current={false} usage="login_needed" updatedAt={ago(120)} source="session" />,
  );
  assert.match(stale, /<div class="font-mono text-\[10px\] text-faint">usage not enabled · only affects the idle-time fallback · <a href="\/settings\?section=accounts&amp;provider=claude"/);
  assert.match(stale, /60% left/);
});

test("an env account with session windows shows them and no usage line", () => {
  const html = draw(
    <QuotaBlock title="relay" windows={[win()]} current={false} usage="not_applicable" updatedAt={ago(1)} source="session" />,
  );
  assert.match(html, /60% left/);
  assert.doesNotMatch(html, /usage (not enabled|unavailable|login expired)|no current data/);
});

test("with no windows, every usage state reads cleanly without inventing 0% or expired rows", () => {
  const block = (usage: "login_needed" | "not_applicable" | "login_expired" | "ready") =>
    draw(<QuotaBlock title="w" windows={[]} current={false} usage={usage} updatedAt={null} />);
  assert.match(block("login_needed"), /<div class="font-mono text-\[10px\] text-faint">usage not enabled · <a/);
  assert.doesNotMatch(block("login_needed"), /idle-time/);
  assert.match(block("login_expired"), /text-warn-fg">usage login expired · <a/);
  assert.match(block("ready"), /no current data/);
  assert.doesNotMatch(block("ready"), /0%|now|expired/);
  assert.doesNotMatch(block("not_applicable"), /usage|no current data|left/);
});

test("past-reset windows are never rendered in QuotaGauges, QuotaWindowRow, or QuotaBlock", () => {
  const past = new Date(Date.now() - 2 * 60 * 60_000).toISOString();
  const future = new Date(Date.now() + 4 * 24 * 60 * 60_000).toISOString();
  const expiredFive = win({ label: "5h", usedPercent: 72, remainingPercent: 28, resetsAt: past });
  const activeWeekly = win({ label: "weekly", windowMinutes: 10080, usedPercent: 33, remainingPercent: 67, resetsAt: future });

  assert.equal(draw(<QuotaWindowRow w={expiredFive} />), "", "past-reset row never renders");
  assert.equal(draw(<QuotaGauges windows={[expiredFive]} />), "", "past-reset gauge never renders");
  const mixedGauges = draw(<QuotaGauges windows={[expiredFive, activeWeekly]} />);
  assert.doesNotMatch(mixedGauges, /28%/);
  assert.match(mixedGauges, /67%/);

  // Weekly-only account (no 5h): renders weekly only, never invents 5h.
  const weeklyOnly = draw(
    <QuotaBlock title="Beta" windows={[activeWeekly]} current={false} usage="ready" updatedAt={ago(1)} source="session" />,
  );
  assert.match(weeklyOnly, /weekly/);
  assert.match(weeklyOnly, /67% left/);
  assert.doesNotMatch(weeklyOnly, /5h/);

  // Account whose stored windows have all passed reset renders clean "no current data", never "now" or 0%.
  const allExpired = draw(
    <QuotaBlock title="Delta" windows={[expiredFive]} current={false} usage="login_expired" updatedAt={ago(72 * 60)} source="probe" />,
  );
  assert.match(allExpired, /usage login expired/);
  assert.match(allExpired, /no current data/);
  assert.doesNotMatch(allExpired, /5h|28% left|0%|now/);

  // An env (`not_applicable`) account whose session windows have all reset also
  // renders "no current data" instead of a bare title-only card.
  const expiredEnv = draw(
    <QuotaBlock title="relay" windows={[expiredFive]} current={false} usage="not_applicable" updatedAt={ago(120)} source="session" />,
  );
  assert.match(expiredEnv, /no current data/);
  assert.doesNotMatch(expiredEnv, /5h|28% left|now/);
});

test("no current data wording is translated in all CJK locales", () => {
  assert.equal(zhCN["no current data"], "暂无当前数据");
  assert.equal(zhTW["no current data"], "暫無目前資料");
  assert.equal(ja["no current data"], "現在のデータなし");
});

test("ClaudeQuotaOverview puts the bound account first in its own bordered card so local login never precedes it", () => {
  const local: ClaudeQuota = {
    plan: "Max 20x",
    tier: "default_max_20x",
    updatedAt: ago(7 * 24 * 60),
    source: "probe",
    windows: [win({ label: "5h", usedPercent: 28, remainingPercent: 72 })],
  };
  const bound: AccountQuota = {
    id: "acc-1",
    label: "Work",
    kind: "oauth_token",
    usageEnabled: true,
    error: "not_logged_in",
    updatedAt: ago(1),
    source: "session",
    windows: [win({ label: "weekly", windowMinutes: 10080, usedPercent: 33, remainingPercent: 67 })],
  };
  const html = draw(<ClaudeQuotaOverview local={local} accounts={[bound]} accountId="acc-1" />);
  const workIdx = html.indexOf("Work");
  const localIdx = html.indexOf("local login");
  const probeIdx = html.indexOf("from /usage");
  assert.ok(workIdx >= 0 && localIdx > workIdx, "bound account renders above local login");
  assert.ok(probeIdx > localIdx, "local login's reading note stays inside the local card below Work");
  assert.doesNotMatch(html, /usage login expired/, "fresh session reading hides expired banner on composer card");
  assert.match(html, /data-quota-card="current"/);
  assert.match(html, /data-quota-card="other"/);

  // When there is no local reading at all on a bound session, do not render an empty local card.
  const noLocal = draw(<ClaudeQuotaOverview local={null} accounts={[bound]} accountId="acc-1" />);
  assert.doesNotMatch(noLocal, /local login/);
});

test("stale wording in CJK locales describes aged data rather than token expiry", () => {
  assert.equal(zhCN.stale, "数据较旧");
  assert.equal(zhTW.stale, "資料較舊");
  assert.equal(ja.stale, "古い値");
});

function windowChunks(html: string): Map<string, string> {
  const chunks = new Map<string, string>();
  const re = /<div data-quota-window="([^"]+)"[\s\S]*?(?=<div data-quota-window="|<\/div><\/div>$)/g;
  for (const m of html.matchAll(re)) {
    chunks.set(m[1].replaceAll("&amp;", "&"), m[0]);
  }
  return chunks;
}

function visibleText(fragment: string): string {
  return fragment.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ").trim();
}

test("AccountQuotaBars shows visible reset times only for windows with resetsAt", () => {
  const fiveReset = new Date(Date.now() + 3 * 3_600_000 + 10 * 60_000).toISOString();
  const weeklyReset = new Date(Date.now() + 4 * 86_400_000 + 5 * 3_600_000).toISOString();
  const agyWindows: QuotaWindow[] = [
    win({ label: "5h (Claude & GPT)", usedPercent: 0, remainingPercent: 100, windowMinutes: 300, resetsAt: null }),
    win({ label: "5h (Gemini)", usedPercent: 48, remainingPercent: 52, windowMinutes: 300, resetsAt: fiveReset }),
    win({ label: "weekly (Claude & GPT)", usedPercent: 0, remainingPercent: 100, windowMinutes: 10080, resetsAt: null }),
    win({ label: "weekly (Gemini)", usedPercent: 51, remainingPercent: 49, windowMinutes: 10080, resetsAt: weeklyReset }),
  ];

  const html = draw(<AccountQuotaBars windows={agyWindows} updatedAt={ago(1)} />);
  const byLabel = windowChunks(html);
  assert.equal(byLabel.size, 4);

  const expectedFive = `↻ ${formatUntil(fiveReset)} · ${formatResetAt(fiveReset)}`;
  const expectedWeekly = `↻ ${formatUntil(weeklyReset)} · ${formatResetAt(weeklyReset)}`;

  const gem5 = byLabel.get("5h (Gemini)")!;
  assert.match(gem5, /data-quota-reset=""/, "Gemini 5h renders visible reset element");
  assert.ok(visibleText(gem5).includes(expectedFive), `expected visible text "${expectedFive}" in "${visibleText(gem5)}"`);
  assert.match(gem5, /title="5h \(Gemini\): 52% left · /, "hover tooltip is preserved");

  const gemW = byLabel.get("weekly (Gemini)")!;
  assert.match(gemW, /data-quota-reset=""/, "Gemini weekly renders visible reset element");
  assert.ok(visibleText(gemW).includes(expectedWeekly), `expected visible text "${expectedWeekly}" in "${visibleText(gemW)}"`);
  assert.match(gemW, /title="weekly \(Gemini\): 49% left · /, "hover tooltip is preserved");

  for (const untouched of ["5h (Claude & GPT)", "weekly (Claude & GPT)"]) {
    const chunk = byLabel.get(untouched)!;
    assert.doesNotMatch(chunk, /data-quota-reset/, `${untouched} must not render a reset element`);
    assert.doesNotMatch(visibleText(chunk), /↻|—|--/, `${untouched} must not invent a reset time or placeholder`);
    assert.match(chunk, /title="[^"]+: 100% left"/, `${untouched} tooltip stays clean without reset time`);
  }
});

test("AccountQuotaBars renders inline reset times for 2-window rows and skips past-reset windows", () => {
  const past = new Date(Date.now() - 2 * 3_600_000).toISOString();
  const fiveReset = new Date(Date.now() + 2 * 3_600_000 + 20 * 60_000).toISOString();
  const weeklyReset = new Date(Date.now() + 4 * 86_400_000 + 5 * 3_600_000).toISOString();
  const html = draw(
    <AccountQuotaBars
      windows={[
        win({ label: "expired", usedPercent: 90, remainingPercent: 10, resetsAt: past }),
        win({ label: "5h", usedPercent: 18, remainingPercent: 82, windowMinutes: 300, resetsAt: fiveReset }),
        win({ label: "weekly", usedPercent: 29, remainingPercent: 71, windowMinutes: 10080, resetsAt: weeklyReset }),
      ]}
      updatedAt={ago(1)}
    />,
  );
  assert.doesNotMatch(html, /expired/);
  assert.match(html, /inline-flex/, "2-window rows keep compact inline layout");
  const expectedFive = `↻ ${formatUntil(fiveReset)} · ${formatResetAt(fiveReset)}`;
  const expectedWeekly = `↻ ${formatUntil(weeklyReset)} · ${formatResetAt(weeklyReset)}`;
  const text = visibleText(html);
  assert.ok(text.includes(expectedFive), `expected "${expectedFive}" in "${text}"`);
  assert.ok(text.includes(expectedWeekly), `expected "${expectedWeekly}" in "${text}"`);
});
