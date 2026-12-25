/*
 * What the site build runs, in Node, to draw the public pages
 * (`web/build/site-build.ts`): the tree the browser draws (`tree.tsx`), as a
 * string. The build sets the few browser objects the pages read before it
 * loads this, and changes them between two drawings (`inBrowser` there).
 */
import { renderToStaticMarkup, renderToString } from "react-dom/server";
import { DOWNLOAD_PATH, type FrontPage, PRICING_PATH, PRIVACY_PATH, SECURITY_PATH, TERMS_PATH } from "@/features/landing/route";
import { drawnMeta, pageViews } from "@/features/landing/site-hooks";
import i18n from "@/i18n";
import { type HubHosts, setHostMode } from "@/lib/hub/hosts";
import { NOT_FOUND, NotFoundPage } from "./not-found";
import { SitePages, withIcons } from "./tree";

export * from "./reader";
export { EAGER_ATTR } from "./pictures";

/** Every public page's path. */
export const PAGE_PATHS: Record<FrontPage, string> = {
  landing: "/",
  download: DOWNLOAD_PATH,
  pricing: PRICING_PATH,
  security: SECURITY_PATH,
  privacy: PRIVACY_PATH,
  terms: TERMS_PATH,
};

export interface Drawn {
  html: string;
  title: string;
  /** `undefined` where the page says none of its own. */
  description: string | undefined;
}

export async function prepare(hosts: HubHosts): Promise<void> {
  if (i18n.language !== "en") throw new Error(`the pages are drawn in English, not in ${i18n.language}`);
  setHostMode(hosts, "site");
  await Promise.all(Object.values(pageViews).map((view) => view.preload()));
}

/** The page at `location.pathname`, for the browser the build's globals describe. */
export function drawPage(): Drawn {
  drawnMeta.title = undefined;
  // React asks for the pictures it draws ahead of the page itself; which ones a page shows is the reader's (`pictures.ts`).
  const html = renderToString(withIcons(<SitePages />)).replace(/^(?:<link rel="preload"[^>]*>)+/, "");
  if (!drawnMeta.title) throw new Error(`${location.pathname} says no title (usePageMeta)`);
  return { html, title: drawnMeta.title, description: drawnMeta.description };
}

/** The page for a path that is none: no script ever takes it over. */
export function drawNotFound(): Drawn {
  return { html: renderToStaticMarkup(withIcons(<NotFoundPage />)), ...NOT_FOUND };
}
