/*
 * The section an address asks for (`/download#manage`, and the old
 * `/download?os=linux`), before the page's own script is in: it goes there
 * too when it takes the page over (`useHashScroll` in
 * `features/landing/page-kit.tsx`), and by then the reader would have been
 * shown the top of the page, and might have moved on from it.
 */
import { type DownloadOs, osOfSearch } from "@/features/landing/get-droppen";
import { DOWNLOAD_PATH, frontPage } from "@/features/landing/route";
import { HOLD_LIMIT_MS } from "./hold";

/** Where the download page starts for the system `?os=` names, as the page itself has it (`test/site-pages.test.tsx` holds the two together). */
const SECTION_FOR: Record<DownloadOs, string> = {
  "macos-app": "",
  "macos-bg": "server",
  linux: "server",
  windows: "browser",
  mobile: "",
};

/** The id of the section to open the page at, `""` for its top. */
export function sectionOfAddress({ pathname, search, hash }: Pick<Location, "pathname" | "search" | "hash">): string {
  if (hash.length > 1) return hash.slice(1);
  const os = frontPage(pathname) === frontPage(DOWNLOAD_PATH) ? osOfSearch(search) : null;
  return os ? SECTION_FOR[os] : "";
}

/**
 * Open the page at its section once all of it is there, and again when the
 * fonts are in, unless the reader has moved it themselves; `ready` is called
 * when the page can be shown. Run while the page is still being read.
 * `window.pageMoved` says so to the page's script (`movedBefore`).
 */
export function arrive(ready: () => void): void {
  const id = sectionOfAddress(location);
  for (const move of ["wheel", "touchstart", "keydown", "pointerdown"]) {
    addEventListener(move, () => (window.pageMoved = true), { passive: true, once: true });
  }
  const go = () => {
    if (!window.pageMoved) document.getElementById(id)?.scrollIntoView();
  };
  // The browser goes to the address's section by itself once the page has loaded, whoever has moved it since: then it is not to find it.
  addEventListener("DOMContentLoaded", () => {
    const section = window.pageMoved ? document.getElementById(id) : null;
    if (!section) return;
    section.removeAttribute("id");
    addEventListener("load", () => setTimeout(() => (section.id = id)));
  });
  // "interactive": the page is all there, and its scripts have yet to run; its stylesheet, which says what scrolls, may be on its way.
  document.addEventListener(
    "readystatechange",
    async () => {
      if (id) {
        await styled();
        go();
        void document.fonts.ready.then(go);
      }
      ready();
    },
    { once: true },
  );
}

/**
 * Every stylesheet of the page in, or not to be had. One that failed before
 * this looks at it never says so again: then the page has loaded, or it has
 * been long enough.
 */
async function styled(): Promise<void> {
  const links = [...document.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')].filter((link) => !link.sheet);
  const said = (target: EventTarget, ...types: string[]) => new Promise<unknown>((done) => types.forEach((type) => target.addEventListener(type, done, { once: true })));
  await Promise.race([Promise.all(links.map((link) => said(link, "load", "error"))), said(window, "load"), new Promise((done) => setTimeout(done, HOLD_LIMIT_MS))]);
}
