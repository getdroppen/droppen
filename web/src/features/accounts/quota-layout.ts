import type { QuotaWindow } from "@/features/accounts/use-accounts";

/**
 * Pure label-parsing, model-grouping, and container-query width planning for
 * `AccountQuotaBars` in Settings › Agents & accounts.
 *
 * Kept React-free so parsing edge cases, grouping/fallback decisions, and
 * ordering invariants can be unit-tested directly.
 */

export interface ParsedQuotaLabel {
  /** Period portion (e.g. `"5h"`, `"weekly"`), or the trimmed raw label when unsplit. */
  period: string;
  /** Trailing parenthesized model/family name (e.g. `"Gemini"`, `"Claude & GPT"`), or `null`. */
  model: string | null;
}

/**
 * Split a server quota window label of the form `"<period> (<model>)"` into
 * its period and model name.
 *
 * Accepts balanced nested parentheses inside `<model>` (e.g. `"5h (Gemini (2.5))"`),
 * and returns `{ period: trimmed, model: null }` without losing information for
 * plain labels (`"weekly"`), empty input, missing whitespace before `(`,
 * unbalanced/multiple top-level groups, or trailing text after `)`.
 */
export function parseQuotaWindowLabel(raw: string): ParsedQuotaLabel {
  const trimmed = raw.trim();
  if (!trimmed || !trimmed.endsWith(")")) {
    return { period: trimmed, model: null };
  }

  let depth = 0;
  let openIdx = -1;
  for (let i = trimmed.length - 1; i >= 0; i--) {
    const ch = trimmed[i];
    if (ch === ")") depth++;
    else if (ch === "(") {
      depth--;
      if (depth === 0) {
        openIdx = i;
        break;
      }
    }
  }

  if (openIdx <= 0 || depth !== 0 || !/\s/.test(trimmed[openIdx - 1] ?? "")) {
    return { period: trimmed, model: null };
  }

  const period = trimmed.slice(0, openIdx).trim();
  const model = trimmed.slice(openIdx + 1, trimmed.length - 1).trim();
  if (!period || !model || period.includes("(") || period.includes(")")) {
    return { period: trimmed, model: null };
  }

  return { period, model };
}

export interface QuotaWindowItem {
  window: QuotaWindow;
  /** Period text in grouped mode, or the original full label in flat mode. */
  label: string;
  /** Model name in grouped mode, or `null` in flat mode. */
  model: string | null;
}

export interface QuotaModelGroup {
  model: string;
  items: QuotaWindowItem[];
}

export type AccountQuotaLayout =
  | { kind: "grouped"; groups: QuotaModelGroup[] }
  | { kind: "flat"; items: QuotaWindowItem[] };

/**
 * Decide whether active quota windows should be grouped by model heading
 * (Antigravity: 2+ models where at least one model has multiple periods) or
 * rendered flat with verbatim labels.
 *
 * If any window lacks a parseable model suffix (e.g. Claude's `"weekly"` +
 * `"weekly (Fable)"`), or fewer than 2 models are present, or no model has
 * multiple periods, falls back to flat mode with original labels intact.
 * Preserves server order for both models and periods within each model.
 */
export function planAccountQuotaLayout(windows: readonly QuotaWindow[]): AccountQuotaLayout {
  const flat = (): AccountQuotaLayout => ({
    kind: "flat",
    items: windows.map((window) => ({ window, label: window.label, model: null })),
  });

  if (windows.length < 2) return flat();

  const byModel = new Map<string, QuotaWindowItem[]>();
  for (const window of windows) {
    const parsed = parseQuotaWindowLabel(window.label);
    if (!parsed.model) return flat();
    let list = byModel.get(parsed.model);
    if (!list) {
      list = [];
      byModel.set(parsed.model, list);
    }
    list.push({ window, label: parsed.period, model: parsed.model });
  }

  if (byModel.size < 2) return flat();

  const groups: QuotaModelGroup[] = [...byModel.entries()].map(([model, items]) => ({ model, items }));
  if (!groups.some((group) => group.items.length >= 2)) return flat();

  return { kind: "grouped", groups };
}

const WIDE_CHAR_RE = /[\u1100-\u115F\u2E80-\uA4CF\uAC00-\uD7A3\uF900-\uFAFF\uFE10-\uFE6F\uFF00-\uFF60\uFFE0-\uFFE6]/;

/** Approximate monospace column count, counting CJK / fullwidth glyphs as 2 columns. */
export function displayColumns(text: string): number {
  let cols = 0;
  for (const ch of text) {
    cols += WIDE_CHAR_RE.test(ch) ? 2 : 1;
  }
  return cols;
}

// Static Tailwind container-query ladders (must remain literal strings for Tailwind v4 scanning).
const INLINE_RESET_LADDER = [
  { rem: 16, cls: "@min-[16rem]/quota:col-span-1 @min-[16rem]/quota:min-w-max @min-[16rem]/quota:leading-4" },
  { rem: 18, cls: "@min-[18rem]/quota:col-span-1 @min-[18rem]/quota:min-w-max @min-[18rem]/quota:leading-4" },
  { rem: 19, cls: "@min-[19rem]/quota:col-span-1 @min-[19rem]/quota:min-w-max @min-[19rem]/quota:leading-4" },
  { rem: 20, cls: "@min-[20rem]/quota:col-span-1 @min-[20rem]/quota:min-w-max @min-[20rem]/quota:leading-4" },
  { rem: 22, cls: "@min-[22rem]/quota:col-span-1 @min-[22rem]/quota:min-w-max @min-[22rem]/quota:leading-4" },
  { rem: 24, cls: "@min-[24rem]/quota:col-span-1 @min-[24rem]/quota:min-w-max @min-[24rem]/quota:leading-4" },
  { rem: 26, cls: "@min-[26rem]/quota:col-span-1 @min-[26rem]/quota:min-w-max @min-[26rem]/quota:leading-4" },
  { rem: 28, cls: "@min-[28rem]/quota:col-span-1 @min-[28rem]/quota:min-w-max @min-[28rem]/quota:leading-4" },
  { rem: 32, cls: "@min-[32rem]/quota:col-span-1 @min-[32rem]/quota:min-w-max @min-[32rem]/quota:leading-4" },
] as const;

const SIDE_BY_SIDE_LADDER = [
  { rem: 22, cls: "@min-[22rem]/quota:flex-row @min-[22rem]/quota:flex-wrap @min-[22rem]/quota:gap-x-6" },
  { rem: 26, cls: "@min-[26rem]/quota:flex-row @min-[26rem]/quota:flex-wrap @min-[26rem]/quota:gap-x-6" },
  { rem: 30, cls: "@min-[30rem]/quota:flex-row @min-[30rem]/quota:flex-wrap @min-[30rem]/quota:gap-x-6" },
  { rem: 34, cls: "@min-[34rem]/quota:flex-row @min-[34rem]/quota:flex-wrap @min-[34rem]/quota:gap-x-6" },
  { rem: 38, cls: "@min-[38rem]/quota:flex-row @min-[38rem]/quota:flex-wrap @min-[38rem]/quota:gap-x-6" },
  { rem: 42, cls: "@min-[42rem]/quota:flex-row @min-[42rem]/quota:flex-wrap @min-[42rem]/quota:gap-x-6" },
] as const;

/**
 * Estimate minimum container width (in rem) needed for a set of quota rows to
 * keep their reset timestamps inline beside `[label] [bar] [pct]` without
 * truncating labels or overflowing the column.
 */
export function estimateRowInlineRem(
  labels: readonly string[],
  resetTexts: readonly string[],
  indentRem = 0,
): number {
  const maxLabelCols = labels.reduce((max, s) => Math.max(max, displayColumns(s)), 0);
  const maxResetCols = resetTexts.reduce((max, s) => Math.max(max, displayColumns(s)), 0);
  // Fixed tracks: bar (2.5rem) + pct (2.1rem) + 2 inner gaps (1rem) = 5.6rem.
  // With an inline reset: +1 gap (0.5rem) + reset text (~0.40rem/col).
  const baseRem = indentRem + maxLabelCols * 0.44 + 5.6;
  if (maxResetCols === 0) return baseRem + 0.5;
  return baseRem + 0.5 + maxResetCols * 0.40 + 0.75;
}

/**
 * Pick the container-query class that promotes all reset timestamps in an
 * account/group to sit inline once `@container/quota` is wide enough. Returns
 * an empty string when even 32rem is not enough (keeping resets cleanly wrapped).
 */
export function inlineResetBreakpointClass(neededRem: number): string {
  for (const step of INLINE_RESET_LADDER) {
    if (neededRem <= step.rem) return step.cls;
  }
  return "";
}

/**
 * Pick the container-query class that arranges model groups side-by-side once
 * `@container/quota` is wide enough for the two widest groups plus their gap.
 */
export function sideBySideGroupsClass(groupInlineRems: readonly number[]): string {
  if (groupInlineRems.length < 2) return "";
  const [first = 0, second = 0] = [...groupInlineRems].sort((a, b) => b - a);
  const neededRem = first + second + 1.5; // 1.5rem = gap-x-6
  for (const step of SIDE_BY_SIDE_LADDER) {
    if (neededRem <= step.rem) return step.cls;
  }
  return "";
}
