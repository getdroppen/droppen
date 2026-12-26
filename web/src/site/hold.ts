import { HOLD_ATTR } from "./reader";

/**
 * The longest a page is kept unseen for the script that shows it in its
 * reader's language: more than slow connections need, which a shorter wait
 * would show the English first. From here to the slowest public page in its
 * reader's language, at a quarter of a computer's speed, it is about 3.5
 * seconds over 1.6 Mbit/s with 150 ms of latency, 13 over 400 kbit/s with
 * 400 ms, and 14 with 2 seconds of latency. Only a request that neither fails
 * nor ends takes all of it: an error shows the page at once.
 */
export const HOLD_LIMIT_MS = 20_000;

/** Whether the first address in `text`, where an error was thrown, is one of a browser extension's: its trouble is not the page's. */
function foreign(text: string): boolean {
  return /[\w-]+:\/\//.exec(text)?.[0].endsWith("-extension://") === true;
}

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
  addEventListener(
    "error",
    (event) => {
      // Of what does not load, only scripts: a picture that is missing does not keep the page from its reader.
      const from = event.target === window ? (event as ErrorEvent).filename : event.target instanceof HTMLScriptElement ? event.target.src : null;
      if (from !== null && !foreign(from)) show();
    },
    true,
  );
  addEventListener("unhandledrejection", (event) => foreign(String((event.reason as Partial<Error> | null | undefined)?.stack)) || show());
  return show;
}
