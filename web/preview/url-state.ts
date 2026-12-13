/**
 * URL query-parameter state for the standalone preview shell.
 *
 * Pure module with no `@/` imports so `preview/main.tsx` can resolve the
 * target route, theme, language, viewport, and chrome visibility before
 * loading the app.
 */
import {
  DEFAULT_SCENARIO_ID,
  getScenarioMeta,
  isScenarioId,
  type PreviewScenarioId,
} from "../fixtures/scenarios/meta";

export type PreviewTheme = "light" | "dark";
export type PreviewLang = "en" | "zh-CN" | "zh-TW" | "ja";
export type PreviewViewport = "full" | "desktop" | "mobile";
/** Which of the recording modal's candidate waveforms to draw: `a` bars, `b` envelope, `c` pulse. */
export type PreviewWave = "a" | "b" | "c";

export const MAX_RECONNECT_HOLD_MS = 600_000;

export interface PreviewUrlConfig {
  scenario: PreviewScenarioId;
  route: string | null;
  theme: PreviewTheme | null;
  lang: PreviewLang | null;
  viewport: PreviewViewport;
  chrome: boolean;
  /** Optional override for `MockServerOptions.reconnectHoldMs` (`null` uses default `3000`). */
  reconnectHoldMs: number | null;
  /** The recording modal's waveform (`null`: the app's own). */
  wave: PreviewWave | null;
}

const PREVIEW_ONLY_PARAMS = [
  "scenario",
  "route",
  "theme",
  "lang",
  "viewport",
  "chrome",
  "reconnectHoldMs",
  "wave",
] as const;

const ENTRY_PATHS = new Set(["/", "/index.html", "/preview", "/preview/", "/preview/index.html"]);

function isTheme(value: string | null): value is PreviewTheme {
  return value === "light" || value === "dark";
}

function isLang(value: string | null): value is PreviewLang {
  return value === "en" || value === "zh-CN" || value === "zh-TW" || value === "ja";
}

function isViewport(value: string | null): value is PreviewViewport {
  return value === "full" || value === "desktop" || value === "mobile";
}

function parseReconnectHoldMs(raw: string | null): number | null {
  if (raw === null) return null;
  const trimmed = raw.trim().toLowerCase();
  if (trimmed === "infinity") return Number.POSITIVE_INFINITY;
  if (!/^\d+$/.test(trimmed)) return null;
  const parsed = Number.parseInt(trimmed, 10);
  if (!Number.isSafeInteger(parsed) || parsed < 0) return null;
  return Math.min(MAX_RECONNECT_HOLD_MS, parsed);
}

/** Accept only same-origin relative paths (reject protocol-relative `//` or `\\`). */
export function sanitizePreviewRoute(raw: string | null): string | null {
  if (!raw) return null;
  const cleaned = raw.replace(/[\t\n\r]/g, "").trim();
  if (!cleaned.startsWith("/")) return null;
  if (cleaned[1] === "/" || cleaned[1] === "\\") return null;
  return cleaned;
}

export function parsePreviewUrl(href: string): PreviewUrlConfig {
  const url = new URL(href, "http://preview.invalid");
  const sp = url.searchParams;
  const scenarioParam = sp.get("scenario");
  const themeParam = sp.get("theme");
  const langParam = sp.get("lang");
  const viewportParam = sp.get("viewport");
  const chromeParam = sp.get("chrome");
  const reconnectHoldMsParam = sp.get("reconnectHoldMs");
  const waveParam = sp.get("wave");

  return {
    scenario: isScenarioId(scenarioParam) ? scenarioParam : DEFAULT_SCENARIO_ID,
    route: sanitizePreviewRoute(sp.get("route")),
    theme: isTheme(themeParam) ? themeParam : null,
    lang: isLang(langParam) ? langParam : null,
    viewport: isViewport(viewportParam) ? viewportParam : "full",
    chrome: chromeParam !== "0" && chromeParam !== "false",
    reconnectHoldMs: parseReconnectHoldMs(reconnectHoldMsParam),
    wave: waveParam === "a" || waveParam === "b" || waveParam === "c" ? waveParam : null,
  };
}

/**
 * Determine the real application path + query string to hand to TanStack Router
 * on initial load, stripping preview-only query parameters.
 */
export function resolveInitialRoute(
  loc: Pick<Location, "pathname" | "search">,
  config: PreviewUrlConfig,
): string {
  if (config.route) return config.route;
  if (ENTRY_PATHS.has(loc.pathname)) {
    return getScenarioMeta(config.scenario).defaultRoute;
  }
  const kept = new URLSearchParams(loc.search);
  for (const key of PREVIEW_ONLY_PARAMS) kept.delete(key);
  const qs = kept.toString();
  return qs ? `${loc.pathname}?${qs}` : loc.pathname;
}

export interface ShareLinkInput {
  origin: string;
  scenario: PreviewScenarioId;
  route: string;
  theme: PreviewTheme;
  lang: PreviewLang;
  viewport?: PreviewViewport;
  chrome?: boolean;
  reconnectHoldMs?: number | null;
}

export function buildPreviewUrl(input: ShareLinkInput): string {
  const sp = new URLSearchParams();
  sp.set("scenario", input.scenario);
  const safeRoute = sanitizePreviewRoute(input.route);
  if (safeRoute && safeRoute !== getScenarioMeta(input.scenario).defaultRoute) {
    sp.set("route", safeRoute);
  }
  sp.set("theme", input.theme);
  sp.set("lang", input.lang);
  if (input.viewport && input.viewport !== "full") {
    sp.set("viewport", input.viewport);
  }
  if (input.chrome === false) sp.set("chrome", "0");
  if (input.reconnectHoldMs === Number.POSITIVE_INFINITY) {
    sp.set("reconnectHoldMs", "infinity");
  } else if (
    typeof input.reconnectHoldMs === "number" &&
    Number.isFinite(input.reconnectHoldMs) &&
    input.reconnectHoldMs >= 0
  ) {
    sp.set("reconnectHoldMs", String(Math.min(MAX_RECONNECT_HOLD_MS, Math.floor(input.reconnectHoldMs))));
  }
  return `${input.origin}/?${sp.toString()}`;
}
