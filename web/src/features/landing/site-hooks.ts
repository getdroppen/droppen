/*
 * What the public pages tell the site build (`src/site`), which draws them
 * ahead of time. Every line that fills these in is behind `import.meta.env`,
 * so no other build keeps any of it.
 */
import type { FrontPage } from "./route";

/**
 * What the page drawn last says of itself, to be written into that page's own
 * `<head>` (`src/site/prerender.tsx`): the one place a page's title and
 * description are written is its `usePageMeta` call.
 */
export const drawnMeta: { title?: string; description?: string } = {};

/** Each page's view (`front-pages.tsx`), to be loaded before the page is drawn or taken over. */
export const pageViews = {} as Record<FrontPage, { preload(): Promise<void> }>;

declare global {
  interface Window {
    /** The reader has moved the page since it was opened (`src/site/arrive.ts`). */
    pageMoved?: boolean;
  }
}

let asked = false;

/**
 * Whether the reader had moved the page before the script that draws it was
 * in: then it is not to be taken to the section its address names. Only the
 * first page can have been there that long, so only the first to ask is told.
 */
export function movedBefore(): boolean {
  if (asked) return false;
  asked = true;
  return window.pageMoved === true;
}
