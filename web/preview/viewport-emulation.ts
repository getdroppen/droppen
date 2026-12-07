/**
 * Viewport width emulation for the standalone preview switcher (`Full` / `1440` / `390`).
 *
 * Why CSSOM + `window.matchMedia` instead of an `<iframe>`:
 * - Preserves live React state, streaming transcripts, pending prompts, and
 *   in-memory mock server state when switching viewports in place.
 * - Compatible with strict static-preview CSP (`frame-src 'none'; frame-ancestors 'none'`).
 * - Triggers both Tailwind CSS `@media` width breakpoints (`@media (width >= 48rem)`,
 *   `@media (max-width: 767px)`, etc.) and `useMediaQuery("(min-width: 768px)")` hooks.
 */
import type { PreviewViewport } from "./url-state";

export const VIEWPORT_EMULATION_WIDTHS: Record<PreviewViewport, number | null> = {
  full: null,
  desktop: 1440,
  mobile: 390,
};

type Tri = { kind: "bool"; value: boolean } | { kind: "expr"; text: string };

const WIDTH_KEYWORD_RE = /\b(?:min-|max-)?width\b/i;
const PREFIX_WIDTH_RE = /^(min-width|max-width|width)\s*:\s*([0-9]*\.?[0-9]+)(px|rem|em)?$/i;
const DOUBLE_RANGE_RE =
  /^([0-9]*\.?[0-9]+)(px|rem|em)?\s*(<=|>=|<|>|=)\s*width\s*(<=|>=|<|>|=)\s*([0-9]*\.?[0-9]+)(px|rem|em)?$/i;
const LEFT_RANGE_RE = /^width\s*(<=|>=|<|>|=)\s*([0-9]*\.?[0-9]+)(px|rem|em)?$/i;
const RIGHT_RANGE_RE = /^([0-9]*\.?[0-9]+)(px|rem|em)?\s*(<=|>=|<|>|=)\s*width$/i;

function parseCssLengthPx(rawValue: string, unit: string | undefined, rootFontSizePx: number): number | null {
  const n = Number(rawValue);
  if (!Number.isFinite(n)) return null;
  if (!unit) return n === 0 ? 0 : null;
  const lower = unit.toLowerCase();
  if (lower === "px") return n;
  if (lower === "rem" || lower === "em") return n * rootFontSizePx;
  return null;
}

function compareLength(lhs: number, op: string, rhs: number): boolean {
  switch (op) {
    case "<":
      return lhs < rhs;
    case "<=":
      return lhs <= rhs;
    case ">":
      return lhs > rhs;
    case ">=":
      return lhs >= rhs;
    case "=":
      return Math.abs(lhs - rhs) < 0.01;
    default:
      return false;
  }
}

function isWrappedInSingleParens(text: string): boolean {
  if (!text.startsWith("(") || !text.endsWith(")")) return false;
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0 && i < text.length - 1) return false;
    }
  }
  return depth === 0;
}

function splitTopLevelCommas(input: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === "(") depth++;
    else if (ch === ")") depth = Math.max(0, depth - 1);
    else if (ch === "," && depth === 0) {
      parts.push(input.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(input.slice(start));
  return parts;
}

function splitTopLevelKeyword(input: string, keyword: "and" | "or"): string[] {
  const parts: string[] = [];
  const len = keyword.length;
  let depth = 0;
  let start = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === "(") {
      depth++;
      continue;
    }
    if (ch === ")") {
      depth = Math.max(0, depth - 1);
      continue;
    }
    if (depth !== 0) continue;
    const prev = i === 0 ? " " : input[i - 1]!;
    const prevBoundary = /\s/.test(prev) || prev === ")";
    if (!prevBoundary) continue;
    if (input.slice(i, i + len).toLowerCase() !== keyword) continue;
    const next = input[i + len];
    const nextBoundary = next !== undefined && (/\s/.test(next) || next === "(");
    if (!nextBoundary) continue;
    parts.push(input.slice(start, i));
    start = i + len;
    i += len - 1;
  }
  parts.push(input.slice(start));
  return parts;
}

function evalWidthAtom(atom: string, widthPx: number, rootFontSizePx: number): boolean | null {
  if (!isWrappedInSingleParens(atom)) return null;
  const inner = atom.slice(1, -1).trim();

  const prefix = PREFIX_WIDTH_RE.exec(inner);
  if (prefix) {
    const target = parseCssLengthPx(prefix[2]!, prefix[3], rootFontSizePx);
    if (target === null) return null;
    const prop = prefix[1]!.toLowerCase();
    if (prop === "min-width") return widthPx >= target;
    if (prop === "max-width") return widthPx <= target;
    return Math.abs(widthPx - target) < 0.01;
  }

  const dbl = DOUBLE_RANGE_RE.exec(inner);
  if (dbl) {
    const left = parseCssLengthPx(dbl[1]!, dbl[2], rootFontSizePx);
    const right = parseCssLengthPx(dbl[5]!, dbl[6], rootFontSizePx);
    if (left === null || right === null) return null;
    return compareLength(left, dbl[3]!, widthPx) && compareLength(widthPx, dbl[4]!, right);
  }

  const leftRange = LEFT_RANGE_RE.exec(inner);
  if (leftRange) {
    const right = parseCssLengthPx(leftRange[2]!, leftRange[3], rootFontSizePx);
    if (right === null) return null;
    return compareLength(widthPx, leftRange[1]!, right);
  }

  const rightRange = RIGHT_RANGE_RE.exec(inner);
  if (rightRange) {
    const left = parseCssLengthPx(rightRange[1]!, rightRange[2], rootFontSizePx);
    if (left === null) return null;
    return compareLength(left, rightRange[3]!, widthPx);
  }

  return null;
}

function evalCondition(raw: string, widthPx: number, rootFontSizePx: number): Tri {
  const text = raw.trim();
  if (!text) return { kind: "bool", value: true };

  const orParts = splitTopLevelKeyword(text, "or");
  if (orParts.length > 1) {
    const kept: string[] = [];
    for (const part of orParts) {
      const res = evalCondition(part, widthPx, rootFontSizePx);
      if (res.kind === "bool") {
        if (res.value) return { kind: "bool", value: true };
      } else {
        kept.push(res.text);
      }
    }
    if (kept.length === 0) return { kind: "bool", value: false };
    if (kept.length === 1) return { kind: "expr", text: kept[0]! };
    return { kind: "expr", text: kept.join(" or ") };
  }

  const andParts = splitTopLevelKeyword(text, "and");
  if (andParts.length > 1) {
    const kept: string[] = [];
    for (const part of andParts) {
      const res = evalCondition(part, widthPx, rootFontSizePx);
      if (res.kind === "bool") {
        if (!res.value) return { kind: "bool", value: false };
      } else {
        kept.push(res.text);
      }
    }
    if (kept.length === 0) return { kind: "bool", value: true };
    if (kept.length === 1) return { kind: "expr", text: kept[0]! };
    return { kind: "expr", text: kept.join(" and ") };
  }

  const notMatch = /^not(?:\s+|(?=\())/i.exec(text);
  if (notMatch) {
    const inner = evalCondition(text.slice(notMatch[0].length), widthPx, rootFontSizePx);
    if (inner.kind === "bool") return { kind: "bool", value: !inner.value };
    return { kind: "expr", text: `not ${inner.text}` };
  }

  if (isWrappedInSingleParens(text)) {
    const atomValue = evalWidthAtom(text, widthPx, rootFontSizePx);
    if (atomValue !== null) return { kind: "bool", value: atomValue };

    const inner = text.slice(1, -1).trim();
    if (WIDTH_KEYWORD_RE.test(inner)) {
      const evaluated = evalCondition(inner, widthPx, rootFontSizePx);
      if (evaluated.kind === "bool") return evaluated;
      const wrapped = isWrappedInSingleParens(evaluated.text) ? evaluated.text : `(${evaluated.text})`;
      return { kind: "expr", text: wrapped };
    }
    return { kind: "expr", text };
  }

  if (text.toLowerCase() === "all") return { kind: "bool", value: true };
  return { kind: "expr", text };
}

function evalSingleMediaQuery(raw: string, widthPx: number, rootFontSizePx: number): string | null {
  const text = raw.trim();
  if (!text || !WIDTH_KEYWORD_RE.test(text)) return null;

  let negated = false;
  let only = false;
  let rest = text;

  const notPrefix = /^not(?:\s+|(?=\())/i.exec(rest);
  if (notPrefix) {
    negated = true;
    rest = rest.slice(notPrefix[0].length).trim();
  } else {
    const onlyPrefix = /^only\s+/i.exec(rest);
    if (onlyPrefix) {
      only = true;
      rest = rest.slice(onlyPrefix[0].length).trim();
    }
  }

  const res = evalCondition(rest, widthPx, rootFontSizePx);
  if (!negated) {
    if (res.kind === "bool") return res.value ? "all" : "not all";
    return only ? `only ${res.text}` : res.text;
  }
  if (res.kind === "bool") return res.value ? "not all" : "all";
  return `not ${res.text}`;
}

/**
 * Rewrite a CSS media query list so width-based features are evaluated against
 * `widthPx` while non-width features (`prefers-color-scheme`, `hover`, `print`,
 * etc.) are preserved. Returns `null` when the query contains no width feature.
 */
export function rewriteMediaQueryForWidth(
  mediaText: string,
  widthPx: number,
  rootFontSizePx = 16,
): string | null {
  if (!WIDTH_KEYWORD_RE.test(mediaText)) return null;

  const queries = splitTopLevelCommas(mediaText);
  const rewritten: string[] = [];
  for (const query of queries) {
    const evaluated = evalSingleMediaQuery(query, widthPx, rootFontSizePx);
    const value = evaluated ?? query.trim();
    if (!value) continue;
    if (value === "all") return "all";
    if (value !== "not all") rewritten.push(value);
  }
  return rewritten.length === 0 ? "not all" : rewritten.join(", ");
}

function hasChildRules(rule: CSSRule): rule is CSSRule & { readonly cssRules: CSSRuleList } {
  return "cssRules" in rule && rule.cssRules != null;
}

function walkMediaRules(rules: CSSRuleList, visit: (rule: CSSMediaRule) => void): void {
  for (let i = 0; i < rules.length; i++) {
    const rule = rules[i];
    if (!rule) continue;
    if (typeof CSSMediaRule !== "undefined" && rule instanceof CSSMediaRule) {
      visit(rule);
    }
    if (hasChildRules(rule)) {
      walkMediaRules(rule.cssRules, visit);
    }
  }
}

function readRootFontSizePx(): number {
  if (typeof window === "undefined" || typeof document === "undefined") return 16;
  const parsed = Number.parseFloat(window.getComputedStyle(document.documentElement).fontSize);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : 16;
}

const originalMediaTexts = new WeakMap<CSSMediaRule, string>();
const trackedMediaRules = new Set<CSSMediaRule>();

function applyStylesheetEmulation(widthPx: number | null): void {
  if (typeof document === "undefined") return;
  if (widthPx === null) {
    for (const rule of trackedMediaRules) {
      const original = originalMediaTexts.get(rule);
      if (original !== undefined) {
        try {
          rule.media.mediaText = original;
        } catch {
          // Rule may belong to a detached stylesheet; ignore.
        }
      }
    }
    trackedMediaRules.clear();
    return;
  }

  const rootFontSizePx = readRootFontSizePx();
  for (let i = 0; i < document.styleSheets.length; i++) {
    const sheet = document.styleSheets[i];
    if (!sheet) continue;
    let rules: CSSRuleList;
    try {
      rules = sheet.cssRules;
    } catch {
      continue;
    }
    walkMediaRules(rules, (rule) => {
      let original = originalMediaTexts.get(rule);
      if (original === undefined) {
        original = rule.media.mediaText;
        if (!WIDTH_KEYWORD_RE.test(original)) return;
        originalMediaTexts.set(rule, original);
      }
      const next = rewriteMediaQueryForWidth(original, widthPx, rootFontSizePx);
      if (next !== null && rule.media.mediaText !== next) {
        rule.media.mediaText = next;
      }
      trackedMediaRules.add(rule);
    });
  }
}

interface TrackedMediaQueryEntry {
  notifyIfChanged: () => void;
}

let emulatedWidthPx: number | null = null;
let installed = false;
let headObserver: MutationObserver | null = null;
const activeMatchMediaEntries = new Set<TrackedMediaQueryEntry>();

function syncHeadObserver(): void {
  if (typeof document === "undefined" || typeof MutationObserver === "undefined") return;
  if (emulatedWidthPx === null) {
    headObserver?.disconnect();
    headObserver = null;
    return;
  }
  if (headObserver) return;
  const target = document.head ?? document.documentElement;
  if (!target) return;
  headObserver = new MutationObserver((mutations) => {
    if (emulatedWidthPx === null) return;
    let needsRescan = false;
    for (const mutation of mutations) {
      for (let i = 0; i < mutation.addedNodes.length; i++) {
        const node = mutation.addedNodes[i];
        if (!(node instanceof Element)) continue;
        if (node.tagName === "STYLE") {
          needsRescan = true;
        } else if (node.tagName === "LINK" && node.getAttribute("rel") === "stylesheet") {
          needsRescan = true;
          node.addEventListener("load", () => {
            if (emulatedWidthPx !== null) applyStylesheetEmulation(emulatedWidthPx);
          });
        }
      }
    }
    if (needsRescan) applyStylesheetEmulation(emulatedWidthPx);
  });
  headObserver.observe(target, { childList: true });
}

function invokeListener(
  listener: EventListenerOrEventListenerObject,
  target: MediaQueryList,
  event: MediaQueryListEvent,
): void {
  if (typeof listener === "function") {
    listener.call(target, event);
  } else {
    listener.handleEvent(event);
  }
}

function createChangeEvent(query: string, matches: boolean): MediaQueryListEvent {
  if (typeof MediaQueryListEvent === "function") {
    return new MediaQueryListEvent("change", { media: query, matches });
  }
  const fallback = new Event("change");
  Object.defineProperties(fallback, {
    matches: { value: matches, enumerable: true },
    media: { value: query, enumerable: true },
  });
  return fallback as MediaQueryListEvent;
}

export interface MatchMediaHost {
  matchMedia: (query: string) => MediaQueryList;
}

/**
 * Wrap `window.matchMedia` once so width-based queries (`useMediaQuery("(min-width: 768px)")`)
 * stay in sync with the active preview viewport while non-width queries
 * (`prefers-color-scheme`, `pointer`, `prefers-reduced-motion`) pass through untouched.
 *
 * Returns an uninstall callback that restores the original `matchMedia` implementation.
 */
export function installViewportEmulation(
  target: MatchMediaHost | undefined = typeof window !== "undefined" ? window : undefined,
): () => void {
  if (installed || !target || typeof target.matchMedia !== "function") {
    return () => undefined;
  }
  installed = true;
  const originalMatchMedia = target.matchMedia;
  const nativeMatchMedia = originalMatchMedia.bind(target);

  target.matchMedia = (query: string): MediaQueryList => {
    const nativeMql = nativeMatchMedia(query);
    if (!WIDTH_KEYWORD_RE.test(query)) return nativeMql;

    const computeMatches = (): boolean => {
      if (emulatedWidthPx === null) return nativeMql.matches;
      const rewritten = rewriteMediaQueryForWidth(query, emulatedWidthPx, readRootFontSizePx());
      if (rewritten === null) return nativeMql.matches;
      if (rewritten === "all") return true;
      if (rewritten === "not all") return false;
      return nativeMatchMedia(rewritten).matches;
    };

    const listeners = new Set<EventListenerOrEventListenerObject>();
    let onchangeHandler: MediaQueryList["onchange"] = null;
    let lastMatches = computeMatches();
    let subscribedNative = false;

    const notifyIfChanged = () => {
      const next = computeMatches();
      if (next === lastMatches) return;
      lastMatches = next;
      const event = createChangeEvent(query, next);
      if (onchangeHandler) onchangeHandler.call(wrapper, event);
      for (const listener of [...listeners]) {
        invokeListener(listener, wrapper, event);
      }
    };

    const entry: TrackedMediaQueryEntry = { notifyIfChanged };

    const updateRegistration = () => {
      const active = listeners.size > 0 || onchangeHandler !== null;
      if (active) {
        activeMatchMediaEntries.add(entry);
        if (!subscribedNative) {
          subscribedNative = true;
          nativeMql.addEventListener("change", notifyIfChanged);
        }
      } else {
        activeMatchMediaEntries.delete(entry);
        if (subscribedNative) {
          subscribedNative = false;
          nativeMql.removeEventListener("change", notifyIfChanged);
        }
      }
    };

    const wrapper: MediaQueryList = {
      get media() {
        return query;
      },
      get matches() {
        lastMatches = computeMatches();
        return lastMatches;
      },
      get onchange() {
        return onchangeHandler;
      },
      set onchange(fn) {
        onchangeHandler = fn;
        updateRegistration();
      },
      addEventListener(type: string, listener: EventListenerOrEventListenerObject | null) {
        if (type === "change" && listener) {
          listeners.add(listener);
          updateRegistration();
        }
      },
      removeEventListener(type: string, listener: EventListenerOrEventListenerObject | null) {
        if (type === "change" && listener) {
          listeners.delete(listener);
          updateRegistration();
        }
      },
      addListener(listener) {
        if (listener) {
          listeners.add(listener as EventListener);
          updateRegistration();
        }
      },
      removeListener(listener) {
        if (listener) {
          listeners.delete(listener as EventListener);
          updateRegistration();
        }
      },
      dispatchEvent(event) {
        if (event.type === "change") {
          for (const listener of [...listeners]) {
            invokeListener(listener, wrapper, event as MediaQueryListEvent);
          }
        }
        return true;
      },
    };

    return wrapper;
  };

  return () => {
    if (!installed) return;
    installed = false;
    emulatedWidthPx = null;
    activeMatchMediaEntries.clear();
    target.matchMedia = originalMatchMedia;
  };
}

export function setEmulatedViewport(viewport: PreviewViewport): void {
  const nextWidth = VIEWPORT_EMULATION_WIDTHS[viewport];
  emulatedWidthPx = nextWidth;
  applyStylesheetEmulation(nextWidth);
  syncHeadObserver();
  for (const entry of [...activeMatchMediaEntries]) {
    entry.notifyIfChanged();
  }
}
