/**
 * The addresses of a site host (`DROPPEN_WEB_ROLE=site`) that are not pages of
 * its own: the app's, which it once opened and now sends to the app host, and
 * the two files a crawler reads.
 */

/**
 * The app's own top-level paths (`src/app/router.tsx`, and the pages of a hub
 * outside it: signing in, `features/cloud/devices-route.ts`, `features/link`).
 * `test/site-build.test.ts` fails when the router has one that is not here.
 */
export const APP_PATHS = [
  "/signin",
  "/signup",
  "/verify",
  "/link",
  "/join",
  "/move",
  "/devices",
  "/account",
  "/login",
  "/setup",
  "/welcome",
  "/sessions",
  "/chat",
  "/files",
  "/terminals",
  "/screens",
  "/apps",
  "/stats",
  "/settings",
  "/updates",
  "/p",
  "/m",
] as const;

/**
 * `dist/_redirects`, as Cloudflare's static assets read it: the app's paths
 * and everything under them, at the same address on the app host (a query goes
 * along by itself, and a browser keeps the fragment); and a page's path with a
 * slash after it, which is the page. Every rule without a `*` first: from the
 * first one with it on, Cloudflare counts each line toward the 100 it takes of
 * those, and drops the rest without a word.
 */
export function redirectsFile(appOrigin: string, pages: readonly string[]): string {
  return [
    ...pages.filter((path) => path !== "/").map((path) => `${path}/ ${path} 200`),
    ...APP_PATHS.map((path) => `${path} ${appOrigin}${path} 302`),
    ...APP_PATHS.map((path) => `${path}/* ${appOrigin}${path}/:splat 302`),
    "",
  ].join("\n");
}

/** `dist/sitemap.xml`. No dates: a build says when it was made, not when a page last changed. */
export function sitemapFile(siteOrigin: string, pages: readonly string[]): string {
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">',
    ...pages.map((path) => `  <url><loc>${siteOrigin}${path}</loc></url>`),
    "</urlset>",
    "",
  ].join("\n");
}

/** `public/robots.txt`, naming the sitemap. */
export function robotsFile(robots: string, siteOrigin: string): string {
  return `${robots.trimEnd()}\n\nSitemap: ${siteOrigin}/sitemap.xml\n`;
}
