import { type Language, pickLanguage } from "@/i18n/match";

/**
 * The language the page will show, as `@/i18n` works it out when it loads
 * (`resolveLanguage(storedLanguagePref())`; `test/site-pages.test.tsx` holds the
 * two together). Said again here because loading `@/i18n` starts it, and the
 * script this is for (`boot.ts`) runs in the head of every page.
 */
export function readerLanguage(): Language {
  let chosen: string | null = null;
  try {
    chosen = localStorage.getItem("rh.lang");
  } catch {
    // No storage: the browser's languages.
  }
  if (chosen === "en" || chosen === "zh-CN" || chosen === "zh-TW" || chosen === "ja") return chosen;
  return pickLanguage([...(navigator.languages ?? []), navigator.language]);
}
