import type { i18n as I18n } from "i18next";
import type { ReactNode } from "react";
import type { Root } from "react-dom/client";
import type { Language } from "./match";

/** A language's translations, as one table (`lang-*.ts`), fetched on demand. */
export type LanguageChunk = () => Promise<{ default: Record<string, string> }>;

export interface LanguageLoader<B extends string = never> {
  /**
   * `lang`'s translations into i18next, fetched once: true once they are in,
   * false when the chunk did not load (logged; the next call fetches it
   * again). A language with no chunk (English: its keys are its words) has
   * nothing to fetch.
   */
  load(lang: Language): Promise<boolean>;
  /**
   * Load an on-demand feature bundle (`cloud`, `welcome`, …) for `lang` (or the
   * page's active/wanted language when omitted). Calling without an explicit
   * `lang` also registers `bundle` as active on this page so later language
   * switches load its chunk for the new language before changing.
   */
  loadBundle(bundle: B, lang?: Language): Promise<boolean>;
  /**
   * Show `lang` once its translations (and any active feature bundles) are in.
   * Until then the page stays in the language it shows, never half translated,
   * and it stays there when they cannot be had (English, at boot); asked again
   * meanwhile, only the language asked for last is shown.
   */
  show(lang: Language): Promise<void>;
  /** Settles once the language asked for last shows, or could not be loaded. */
  shown(): Promise<void>;
  /**
   * Retry any pending language switch or active feature bundle that previously
   * failed to load (e.g. when connectivity returns on `window`'s `online` event).
   */
  retryPending(): Promise<void>;
  /** The language currently requested (`show`), or the active i18next language. */
  target(): Language;
}

export function languageLoader<B extends string = never>(
  i18n: I18n,
  chunks: Partial<Record<Language, LanguageChunk>>,
  bundles?: Partial<Record<B, Partial<Record<Language, LanguageChunk>>>>,
): LanguageLoader<B> {
  const loading = new Map<Language, Promise<boolean>>();
  const bundleLoading = new Map<string, Promise<boolean>>();
  const activeBundles = new Set<B>();
  const failedBundles = new Set<B>();
  let wanted: Language | null = null;
  let last: Promise<void> = Promise.resolve();

  const load = (lang: Language): Promise<boolean> => {
    const chunk = chunks[lang];
    if (!chunk) return Promise.resolve(true);
    let pending = loading.get(lang);
    if (pending === undefined) {
      pending = chunk()
        .then((tables) => {
          // Over what a page added to the language meanwhile (the public
          // pages' tables, added never overwriting): a key the app's tables
          // translate keeps their words, as when they were there first.
          i18n.addResourceBundle(lang, "translation", tables.default, true, true);
          return true;
        })
        .catch((err: unknown) => {
          loading.delete(lang);
          console.error(`the ${lang} translations did not load; the page stays in ${i18n.language}`, err);
          return false;
        });
      loading.set(lang, pending);
    }
    return pending;
  };

  const loadBundleFor = (bundle: B, lang: Language, notifyIfActive: boolean): Promise<boolean> => {
    const chunk = bundles?.[bundle]?.[lang];
    if (!chunk) {
      failedBundles.delete(bundle);
      return Promise.resolve(true);
    }
    const key = `${bundle}:${lang}`;
    let pending = bundleLoading.get(key);
    if (pending === undefined) {
      pending = chunk()
        .then((tables) => {
          failedBundles.delete(bundle);
          i18n.addResourceBundle(lang, "translation", tables.default, true, true);
          if (notifyIfActive && i18n.language === lang) i18n.emit("languageChanged", lang);
          return true;
        })
        .catch((err: unknown) => {
          bundleLoading.delete(key);
          if (activeBundles.has(bundle)) failedBundles.add(bundle);
          console.error(`the ${lang} ${bundle} translations did not load`, err);
          return false;
        });
      bundleLoading.set(key, pending);
    }
    return pending;
  };

  const target = (): Language => wanted ?? (i18n.language as Language);

  const loadBundle = (bundle: B, lang?: Language): Promise<boolean> => {
    if (lang === undefined) activeBundles.add(bundle);
    const chosen = lang ?? target();
    return loadBundleFor(bundle, chosen, lang === undefined);
  };

  const show = (lang: Language): Promise<void> => {
    wanted = lang;
    const basePromise = load(lang);
    const bundlePromises = [...activeBundles].map((bundle) => loadBundleFor(bundle, lang, false));
    last = Promise.all([basePromise, ...bundlePromises]).then(async (results) => {
      const allLoaded = results.every(Boolean);
      if (wanted === lang && allLoaded && i18n.language !== lang) await i18n.changeLanguage(lang);
    });
    return last;
  };

  const retryPending = async (): Promise<void> => {
    if (wanted !== null && i18n.language !== wanted) {
      await show(wanted);
      return;
    }
    if (failedBundles.size === 0) return;
    const lang = target();
    await Promise.all([...failedBundles].map((bundle) => loadBundleFor(bundle, lang, true)));
  };

  return { load, loadBundle, show, shown: () => last, retryPending, target };
}

/**
 * `root`, drawing nothing until `shown` settles or `waitMs` have passed:
 * whatever is rendered into it first appears in the page's language, not in
 * English while that language's translations are on their way — unless they
 * take longer than that, when the page is drawn in what it has (English) and
 * changes language once they come, rather than stay blank. Renders keep
 * their order, and happen however `shown` settles.
 *
 * `wrap` is the app's own context around every page it draws (`main.tsx`
 * passes the icon weight). It is applied here, at the one root every page
 * goes through, so the app's shell, the public pages and the hub's chunks are
 * all drawn inside it without each of them remembering to.
 */
export function rootAfter(root: Root, shown: Promise<void>, waitMs: number, wrap?: (children: ReactNode) => ReactNode): Root {
  const ready = new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, waitMs);
    const done = () => {
      clearTimeout(timer);
      resolve();
    };
    shown.then(done, done);
  });
  const after = (then: () => void) => void ready.then(then);
  const drawn = (children: ReactNode) => (wrap ? wrap(children) : children);
  return {
    render: (children) => after(() => root.render(drawn(children))),
    unmount: () => after(() => root.unmount()),
  };
}
