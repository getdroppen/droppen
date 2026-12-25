import { HOLD_ATTR } from "./reader";

/**
 * The longest a page is kept unseen for the script that shows it in its
 * reader's language: more than slow connections need, which a shorter wait
 * would show the English first. From here to the last of the public pages in
 * its reader's language, at a quarter of a computer's speed, it is 3.4 seconds
 * over 1.6 Mbit/s with 150 ms of latency, 12.7 over 400 kbit/s with 400 ms,
 * and 13.9 with 2 seconds of latency. Only a request that neither fails nor
 * ends takes all of it: an error shows the page at once.
 */
export const HOLD_LIMIT_MS = 20_000;

/**
 * Keep the page unseen, and the tab under `title` if one is given, until what
 * this returns is called or the page's script has the page (`forget`). An
 * error nobody caught, a script that did not load and {@link HOLD_LIMIT_MS}
 * end it too: the page as it came is better than none.
 */
export function holdPage(title?: string): () => void {
  const html = document.documentElement;
  const own = document.title;
  html.setAttribute(HOLD_ATTR, "");
  if (title !== undefined) document.title = title;
  const show = () => {
    if (!html.hasAttribute(HOLD_ATTR)) return;
    html.removeAttribute(HOLD_ATTR);
    document.title = own;
  };
  setTimeout(show, HOLD_LIMIT_MS);
  // Of what does not load, only scripts: a picture that is missing does not keep the page from its reader.
  addEventListener("error", (event) => (event.target === window || event.target instanceof HTMLScriptElement) && show(), true);
  addEventListener("unhandledrejection", show);
  return show;
}
