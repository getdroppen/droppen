/**
 * URL query-parameter state for the standalone preview shell.
 *
 * Pure module with no `@/` imports so `preview/main.tsx` can resolve the
 * target route, theme, language, and chrome visibility before loading the app.
 */
import {
  DEFAULT_SCENARIO_ID,
  getScenarioMeta,
  isScenarioId,
  type PreviewScenarioId,
} from "../fixtures/scenarios/meta";

export type PreviewTheme = "light" | "dark";
export type PreviewLang = "en" | "zh-CN" | "zh-TW" | "ja";
export type PreviewMode = "local" | "desktop" | "cloud";
export type PreviewViewport = "full" | "desktop" | "mobile";

export interface PreviewUrlConfig {
  scenario: PreviewScenarioId;
  mode: PreviewMode;
  route: string | null;
  theme: PreviewTheme | null;
  lang: PreviewLang | null;
  viewport: PreviewViewport;
  chrome: boolean;
}

const PREVIEW_ONLY_PARAMS = [
  "scenario",
  "mode",
  "route",
  "theme",
  "lang",
  "viewport",
  "chrome",
] as const;

const ENTRY_PATHS = new Set(["/", "/index.html", "/preview", "/preview/", "/preview/index.html"]);

function isTheme(value: string | null): value is PreviewTheme {
  return value === "light" || value === "dark";
}

function isLang(value: string | null): value is PreviewLang {
  return value === "en" || value === "zh-CN" || value === "zh-TW" || value === "ja";
}

function isMode(value: string | null): value is PreviewMode {
  return value === "local" || value === "desktop" || value === "cloud";
}

function isViewport(value: string | null): value is PreviewViewport {
  return value === "full" || value === "desktop" || value === "mobile";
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
  const modeParam = sp.get("mode");
  const themeParam = sp.get("theme");
  const langParam = sp.get("lang");
  const viewportParam = sp.get("viewport");
  const chromeParam = sp.get("chrome");

  return {
    scenario: isScenarioId(scenarioParam) ? scenarioParam : DEFAULT_SCENARIO_ID,
    mode: isMode(modeParam) ? modeParam : "local",
    route: sanitizePreviewRoute(sp.get("route")),
    theme: isTheme(themeParam) ? themeParam : null,
    lang: isLang(langParam) ? langParam : null,
    viewport: isViewport(viewportParam) ? viewportParam : "full",
    chrome: chromeParam !== "0" && chromeParam !== "false",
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
  chrome?: boolean;
  mode?: PreviewMode;
  viewport?: PreviewViewport;
}

export function buildPreviewUrl(input: ShareLinkInput): string {
  const sp = new URLSearchParams();
  sp.set("scenario", input.scenario);
  if (input.mode && input.mode !== "local") sp.set("mode", input.mode);
  const safeRoute = sanitizePreviewRoute(input.route);
  if (safeRoute && safeRoute !== getScenarioMeta(input.scenario).defaultRoute) {
    sp.set("route", safeRoute);
  }
  sp.set("theme", input.theme);
  sp.set("lang", input.lang);
  if (input.viewport && input.viewport !== "full") sp.set("viewport", input.viewport);
  if (input.chrome === false) sp.set("chrome", "0");
  return `${input.origin}/?${sp.toString()}`;
}
